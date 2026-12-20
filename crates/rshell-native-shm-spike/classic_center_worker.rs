//! The native system panel's sampler exists only while a sampled tab is visible.
use crate::classic_system::{Sample, Sampler, Ticket};
use std::{
    io,
    os::{
        fd::{AsRawFd, RawFd},
        unix::net::UnixDatagram,
    },
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
};

pub(crate) struct SystemWorker {
    stopped: Arc<AtomicBool>,
    wake: UnixDatagram,
    tx: SyncSender<Ticket>,
    rx: Receiver<Sample>,
}

impl SystemWorker {
    pub(crate) fn new() -> io::Result<Self> {
        Self::for_sampler(Sampler::linux())
    }

    pub(crate) fn for_sampler(sampler: Sampler) -> io::Result<Self> {
        Self::spawn(move |ticket, stopped| {
            sampler.sample_until(ticket, || stopped.load(Ordering::Acquire))
        })
    }

    fn spawn(
        mut sample: impl FnMut(Ticket, &AtomicBool) -> Option<Sample> + Send + 'static,
    ) -> io::Result<Self> {
        let (wake, send) = UnixDatagram::pair()?;
        wake.set_nonblocking(true)?;
        send.set_nonblocking(true)?;
        let (tx, work) = mpsc::sync_channel(1);
        let (done, rx) = mpsc::sync_channel(1);
        let stopped = Arc::new(AtomicBool::new(false));
        let cancel = stopped.clone();
        thread::Builder::new()
            .name("classic-center".into())
            .spawn(move || {
                while let Ok(ticket) = work.recv() {
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                    if let Some(result) = sample(ticket, &cancel)
                        && !cancel.load(Ordering::Acquire)
                    {
                        // There is never a producer backlog. Closing the tab also
                        // drops the reply receiver, so it cannot retain the worker.
                        if done.send(result).is_err() {
                            break;
                        }
                        let _ = send.send(&[1]);
                    }
                }
            })?;
        Ok(Self {
            stopped,
            wake,
            tx,
            rx,
        })
    }

    pub(crate) fn wake_fd(&self) -> RawFd {
        self.wake.as_raw_fd()
    }

    pub(crate) fn request(&self, ticket: Ticket) -> bool {
        self.tx.try_send(ticket).is_ok()
    }

    pub(crate) fn drain(&self) -> impl Iterator<Item = Sample> {
        while self.wake.recv(&mut [0]).is_ok() {}
        self.rx.try_iter()
    }
}

impl Drop for SystemWorker {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        // Channel and the private wake descriptor drop immediately. A bounded
        // in-flight sample cooperatively stops without joining on the UI thread.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classic_system::{Model, Tab};
    use std::time::{Duration, Instant};

    #[test]
    fn closing_a_sampled_tab_notifies_work_already_in_flight() {
        let (signals, entered) = mpsc::channel();
        let worker = SystemWorker::spawn(move |_, stopped| {
            signals.send(false).unwrap();
            let limit = Instant::now() + Duration::from_secs(2);
            while !stopped.load(Ordering::Acquire) && Instant::now() < limit {
                thread::sleep(Duration::from_millis(1));
            }
            signals.send(stopped.load(Ordering::Acquire)).unwrap();
            None
        })
        .unwrap();
        let now = Instant::now();
        let mut model = Model::default();
        model.set_visible_tab(Some(Tab::Tasks), now);
        assert!(worker.request(model.take_due(now).unwrap()));
        assert_eq!(entered.recv_timeout(Duration::from_secs(2)), Ok(false));
        model.set_visible_tab(None, now);
        drop(worker);
        assert_eq!(entered.recv_timeout(Duration::from_secs(2)), Ok(true));
        assert!(model.next_deadline().is_none());
    }
}
