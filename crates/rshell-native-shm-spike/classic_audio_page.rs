//! Own exactly one audio worker while the optional Audio page is open.
//! The Wayland thread only queues requests and drains a nonblocking wake fd.
use crate::classic_audio::{
    Action, Error, Executor, Model, Pactl, Reply, Request, Snapshot, Target,
};
use std::{
    io,
    os::{
        fd::{AsRawFd, RawFd},
        unix::net::UnixDatagram,
    },
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread,
};

#[derive(Clone, Copy, Eq, PartialEq)]
enum Pending {
    Refresh,
    Action,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Revision {
    page: u64,
    request: u64,
}

pub(crate) struct AudioPage {
    generation: u64,
    model: Model,
    requests: Option<SyncSender<Request>>,
    replies: Receiver<Reply>,
    wake: UnixDatagram,
    pending: Option<Pending>,
    explicit_refresh: bool,
    action_error: Option<Error>,
}

struct WakeSender(UnixDatagram);

impl WakeSender {
    fn notify(&self) {
        // If a nonblocking write ever encounters a full receive queue, that
        // queue already has a wake notification. Closing the page is harmless.
        let _ = self.0.send(&[1]);
    }
}

impl Drop for WakeSender {
    fn drop(&mut self) {
        self.notify();
    }
}

impl AudioPage {
    pub fn open() -> io::Result<Self> {
        Self::open_with_executor(Pactl)
    }

    pub fn open_with_executor(mut executor: impl Executor + Send + 'static) -> io::Result<Self> {
        let (wake, worker_wake) = UnixDatagram::pair()?;
        wake.set_nonblocking(true)?;
        worker_wake.set_nonblocking(true)?;
        let (requests, jobs) = mpsc::sync_channel::<Request>(1);
        let (results, replies) = mpsc::sync_channel(1);
        let worker_wake = WakeSender(worker_wake);
        thread::Builder::new()
            .name("rshell-audio-page".into())
            .spawn(move || {
                while let Ok(request) = jobs.recv() {
                    let reply = request.run(&mut executor);
                    // No second request can be issued before the main thread has
                    // drained the first reply. Never block even if it stalls.
                    if results.try_send(reply).is_err() {
                        break;
                    }
                    worker_wake.notify();
                }
                // Publish channel closure before the last wake so a failed worker
                // can be distinguished from an outstanding request.
                drop(results);
                drop(worker_wake);
            })?;

        let mut model = Model::default();
        model.set_visible(true);
        static NEXT_PAGE: AtomicU64 = AtomicU64::new(1);
        let mut page = Self {
            generation: NEXT_PAGE.fetch_add(1, Ordering::Relaxed),
            model,
            requests: Some(requests),
            replies,
            wake,
            pending: None,
            explicit_refresh: false,
            action_error: None,
        };
        page.refresh();
        Ok(page)
    }

    pub fn wake_fd(&self) -> RawFd {
        self.wake.as_raw_fd()
    }

    pub fn model(&self) -> &Model {
        &self.model
    }

    pub fn revision(&self) -> Revision {
        Revision {
            page: self.generation,
            request: self.model.revision(),
        }
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.model.snapshot.as_ref()
    }

    pub fn action_error(&self) -> Option<Error> {
        self.action_error
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// Enqueue at most one explicit follow-up while a request is in flight.
    pub fn refresh(&mut self) -> bool {
        if self.pending.is_some() {
            self.explicit_refresh = true;
            return true;
        }
        let Some(request) = self.model.request_refresh() else {
            return false;
        };
        self.send(request, Pending::Refresh)
    }

    pub fn action(&mut self, painted_revision: Revision, target: &Target, action: Action) -> bool {
        if self.pending.is_some() || painted_revision.page != self.generation {
            return false;
        }
        let Some(request) = self
            .model
            .request_action(painted_revision.request, target, action)
        else {
            return false;
        };
        self.action_error = None;
        self.send(request, Pending::Action)
    }

    fn send(&mut self, request: Request, kind: Pending) -> bool {
        if self
            .requests
            .as_ref()
            .is_some_and(|tx| tx.try_send(request).is_ok())
        {
            self.pending = Some(kind);
            return true;
        }
        self.worker_unavailable();
        false
    }

    fn worker_unavailable(&mut self) {
        self.close();
        self.model.error = Some(Error::Unavailable);
    }

    /// Returns true if UI state changed. The single reply is dequeued only
    /// after waking; callers can also invoke this as a nonblocking check.
    pub fn drain(&mut self) -> bool {
        while self.wake.recv(&mut [0]).is_ok() {}
        if self.requests.is_none() {
            return false;
        }
        let reply = match self.replies.try_recv() {
            Ok(reply) => reply,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.worker_unavailable();
                return true;
            }
        };
        let was_action = self.pending == Some(Pending::Action);
        // Keep the previous rows visible during the follow-up refresh for
        // an action. Action controls are locked by pending/revision until fresh.
        let previous = if was_action {
            self.model.snapshot.take()
        } else {
            None
        };
        if !self.model.accept(reply) {
            if was_action {
                self.model.snapshot = previous;
            }
            return false;
        }
        self.pending = None;
        if was_action {
            self.action_error = self.model.error;
            self.model.snapshot = previous;
        }
        let explicit = std::mem::take(&mut self.explicit_refresh);
        if was_action || explicit || self.model.needs_refresh {
            self.refresh();
        }
        true
    }

    /// Cancel even a request already handed to the worker. Don't join on the
    /// Wayland thread: the worker observes cancellation in its bounded executor
    /// or exits on channel closure. A launched server command cannot be undone.
    pub fn close(&mut self) {
        self.model.set_visible(false);
        self.requests.take();
        self.pending = None;
        self.explicit_refresh = false;
        self.action_error = None;
    }
}

impl Drop for AudioPage {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::VecDeque,
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };

    const INFO: &[u8] =
        br#"{"cookie":"0001:20ab","default_sink_name":"out.1","default_source_name":"in.1"}"#;
    const OUT: &[u8] = br#"[{"index":3,"name":"out.1","description":"Speakers","mute":false,
          "channel_map":"mono","volume":{"mono":{"value":31457}}}]"#;
    const EMPTY: &[u8] = b"[]";

    type Call = Vec<String>;
    struct Mock {
        results: VecDeque<Result<&'static [u8], Error>>,
        calls: mpsc::Sender<Call>,
    }

    impl Executor for Mock {
        fn run(&mut self, args: &[&str], _: Instant, _: &AtomicBool) -> Result<Vec<u8>, Error> {
            self.calls
                .send(args.iter().map(|s| (*s).into()).collect())
                .unwrap();
            self.results
                .pop_front()
                .unwrap_or(Err(Error::CommandFailed))
                .map(<[u8]>::to_vec)
        }
    }

    fn open(results: Vec<Result<&'static [u8], Error>>) -> (AudioPage, Receiver<Call>) {
        let (calls, log) = mpsc::channel();
        (
            AudioPage::open_with_executor(Mock {
                results: results.into(),
                calls,
            })
            .unwrap(),
            log,
        )
    }

    fn snapshot_inputs() -> [Result<&'static [u8], Error>; 4] {
        [Ok(INFO), Ok(OUT), Ok(EMPTY), Ok(EMPTY)]
    }

    fn wake(page: &AudioPage) {
        let mut p = libc::pollfd {
            fd: page.wake_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one writable pollfd; page owns the descriptor throughout.
        assert_eq!(unsafe { libc::poll(&mut p, 1, 2000) }, 1);
    }

    #[test]
    fn one_worker_initial_refresh_and_one_followup_after_action() {
        let outcomes = snapshot_inputs()
            .into_iter()
            .chain([Ok(INFO), Ok(OUT), Ok(&b""[..])])
            .chain(snapshot_inputs())
            .collect();
        let (mut page, calls) = open(outcomes);
        assert!(page.busy());
        wake(&page);
        assert!(page.drain());
        let target = page.snapshot().unwrap().outputs[0].target.clone();
        let revision = page.revision();
        assert!(page.action(revision, &target, Action::SetMute(true)));
        assert!(!page.action(revision, &target, Action::SetMute(true)));
        assert!(page.refresh()); // coalesced into the post-action refresh
        assert!(page.refresh());
        wake(&page);
        assert!(page.drain());
        assert!(page.busy() && page.snapshot().is_some());
        wake(&page);
        assert!(page.drain());
        assert!(!page.busy());
        assert!(!page.action(revision, &target, Action::SetMute(true)));
        let commands = calls.try_iter().collect::<Vec<_>>();
        assert_eq!(commands.len(), 11);
        assert_eq!(commands[6], vec!["set-sink-mute", "out.1", "1"]);
        assert_eq!(page.action_error(), None);
        page.close();
        let (mut reopened, _reopened_calls) = open(snapshot_inputs().into());
        wake(&reopened);
        assert!(reopened.drain());
        // The numeric model revision may repeat on a new AudioPage instance.
        assert_eq!(reopened.revision().request, revision.request);
        assert!(!reopened.action(revision, &target, Action::SetMute(true)));
    }

    #[test]
    fn backend_timeout_keeps_page_idle_until_explicit_retry() {
        let outcomes = [Err(Error::Timeout)]
            .into_iter()
            .chain(snapshot_inputs())
            .collect();
        let (mut page, calls) = open(outcomes);
        wake(&page);
        assert!(page.drain());
        assert_eq!(page.model().error, Some(Error::Timeout));
        assert!(page.snapshot().is_none() && !page.busy());
        assert_eq!(calls.try_iter().count(), 1);
        assert!(page.refresh());
        wake(&page);
        assert!(page.drain());
        assert!(page.snapshot().is_some());
        assert_eq!(calls.try_iter().count(), 4);
    }

    struct Held {
        entered: mpsc::Sender<()>,
        done: mpsc::Sender<bool>,
    }

    impl Executor for Held {
        fn run(
            &mut self,
            _: &[&str],
            deadline: Instant,
            cancelled: &AtomicBool,
        ) -> Result<Vec<u8>, Error> {
            self.entered.send(()).unwrap();
            loop {
                if cancelled.load(Ordering::Acquire) {
                    self.done.send(true).unwrap();
                    return Err(Error::Stale);
                }
                if Instant::now() >= deadline {
                    self.done.send(false).unwrap();
                    return Err(Error::Timeout);
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    #[test]
    fn close_revokes_an_inflight_request_and_ignores_its_reply() {
        let (entered, waiting) = mpsc::channel();
        let (done, cancelled) = mpsc::channel();
        let mut page = AudioPage::open_with_executor(Held { entered, done }).unwrap();
        waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        page.close();
        assert!(cancelled.recv_timeout(Duration::from_secs(2)).unwrap());
        wake(&page);
        assert!(!page.drain());
        assert!(!page.busy() && page.model().error.is_none() && page.snapshot().is_none());
        assert!(!page.refresh());
    }
}
