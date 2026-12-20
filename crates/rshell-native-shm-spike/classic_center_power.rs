//! Explicit confirmation state for the optional center. No execution here.
use crate::classic_power::Action;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Confirmation {
    pub action: Action,
    nonce: u64,
}

#[derive(Default)]
pub(crate) struct PowerGate {
    nonce: u64,
    pending: Option<Confirmation>,
}

impl PowerGate {
    pub fn offer(&mut self, action: Action) -> Option<Confirmation> {
        if !matches!(action, Action::Sleep | Action::Restart | Action::Shutdown) {
            return None;
        }
        self.nonce = self.nonce.wrapping_add(1);
        let pending = Confirmation {
            action,
            nonce: self.nonce,
        };
        self.pending = Some(pending);
        Some(pending)
    }

    pub fn pending(&self) -> Option<Confirmation> {
        self.pending
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }

    /// Only a still-shown confirmation may be accepted, once. A stale hit or
    /// key event never consumes a different pending action.
    pub fn decide(&mut self, shown: Confirmation, accepted: bool) -> Option<Action> {
        if self.pending != Some(shown) {
            return None;
        }
        self.pending = None;
        accepted.then_some(shown.action)
    }
}

/// One physical activation per press, independent of the compositor's
/// repeat policy. Keep it armed until the same raw key releases.
#[derive(Default)]
pub(crate) struct ActivationKey(Option<u32>);

impl ActivationKey {
    pub fn press(&mut self, code: u32) -> bool {
        if self.0.is_some() {
            return false;
        }
        self.0 = Some(code);
        true
    }

    pub fn release(&mut self, code: u32) {
        if self.0 == Some(code) {
            self.0 = None;
        }
    }

    pub fn sync_focus(&mut self, pressed: Option<u32>) {
        self.0 = pressed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_requires_release_of_the_same_physical_key() {
        let mut latch = ActivationKey::default();
        assert!(latch.press(28));
        assert!(!latch.press(28));
        latch.release(57);
        assert!(!latch.press(57));
        latch.release(28);
        assert!(latch.press(57));
        latch.sync_focus(Some(28));
        assert!(!latch.press(28));
        latch.sync_focus(None);
        assert!(latch.press(28));
    }

    #[test]
    fn cancel_dismissal_and_stale_confirmations_never_consume_new_actions() {
        let mut gate = PowerGate::default();
        assert!(gate.offer(Action::SignOut).is_none());
        let before = gate.offer(Action::Sleep).unwrap();
        gate.cancel();
        assert_eq!(gate.decide(before, true), None);
        let after = gate.offer(Action::Restart).unwrap();
        assert_eq!(gate.decide(before, true), None);
        assert_eq!(gate.pending(), Some(after));
        assert_eq!(gate.decide(after, false), None);
        assert_eq!(gate.decide(after, true), None);
        let offered = gate.offer(Action::Shutdown).unwrap();
        assert_eq!(gate.decide(offered, true), Some(Action::Shutdown));
        assert_eq!(gate.decide(offered, true), None);
    }
}
