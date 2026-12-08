//! Shared clipboard conflict ordering. Host wins simultaneous copies.
/// Which copy is the newest. Seqs count each side's own copies from 1.
#[derive(Debug)]
pub struct Order {
    host: bool,
    /// Our newest copy, and the newest remote seq we knew of when it was made.
    local: u32,
    local_seen: u32,
    /// The newest remote seq heard of (offer or data).
    remote: u32,
    applied: u32,
}

impl Order {
    pub fn new(host: bool) -> Order {
        Order {
            host,
            local: 0,
            local_seen: 0,
            remote: 0,
            applied: 0,
        }
    }

    /// The user copied here: the new copy's (seq, seen).
    pub fn local_copy(&mut self) -> (u32, u32) {
        self.local += 1;
        self.local_seen = self.remote;
        (self.local, self.local_seen)
    }

    /// The copy just numbered was not sent: the next one takes its seq, or the
    /// other side's `seen` could never reach `local` and the host would drop
    /// every copy from the viewer.
    pub fn unsent(&mut self) {
        self.local -= 1;
    }

    pub fn heard(&mut self, seq: u32) {
        self.remote = self.remote.max(seq);
    }

    /// Whether remote copy `seq` can still be the newest (else stop receiving it).
    pub fn wanted(&self, seq: u32) -> bool {
        seq >= self.remote && seq > self.applied && self.local_seen < seq
    }

    /// A queued remote selection is still current until a newer local/remote copy.
    pub fn applied_is_current(&self, seq: u32) -> bool {
        self.applied == seq && self.remote == seq && self.local_seen < seq
    }

    /// Remote copy `seq`, made knowing our copy `seen`, has arrived: true to put it on the clipboard.
    pub fn apply(&mut self, seq: u32, seen: u32) -> bool {
        self.heard(seq);
        // Made after our newest copy reached the other side, or at the same
        // moment as it (neither knew of the other): then the host's wins.
        let ok = self.wanted(seq) && (seen >= self.local || !self.host);
        if ok {
            self.applied = seq;
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_copy_supersedes_a_remote_selection_queued_for_the_ui() {
        let mut order = Order::new(false);
        assert!(order.apply(1, 0));
        assert!(order.applied_is_current(1));
        order.local_copy();
        assert!(!order.applied_is_current(1));
        assert!(order.apply(2, 1));
        assert!(order.applied_is_current(2));
        order.heard(3);
        assert!(!order.applied_is_current(2));
    }

    #[test]
    fn a_copy_made_after_the_other_arrived_wins() {
        let (mut h, mut v) = (Order::new(true), Order::new(false));
        let (s, seen) = v.local_copy();
        assert!(h.apply(s, seen));
        // The host copies after that: the viewer takes it.
        let (s, seen) = h.local_copy();
        assert_eq!(seen, 1);
        v.heard(s);
        assert!(v.apply(s, seen));
        // And the viewer may copy again on top.
        let (s, seen) = v.local_copy();
        assert!(h.apply(s, seen));
    }

    #[test]
    fn a_local_copy_while_a_transfer_is_on_its_way_wins() {
        let (mut h, mut v) = (Order::new(true), Order::new(false));
        let (s, seen) = h.local_copy();
        v.heard(s);
        // The user copies on the viewer before the host's image has arrived.
        let (vs, vseen) = v.local_copy();
        assert_eq!(vseen, 1);
        assert!(!v.wanted(s));
        assert!(!v.apply(s, seen));
        // The host takes the viewer's copy: it was made knowing the host's.
        assert!(h.apply(vs, vseen));
    }

    #[test]
    fn copies_at_the_same_moment_end_the_same_on_both_sides() {
        let (mut h, mut v) = (Order::new(true), Order::new(false));
        let (hs, hseen) = h.local_copy();
        let (vs, vseen) = v.local_copy();
        // Neither knew of the other: the host keeps its own, the viewer takes it.
        assert!(!h.apply(vs, vseen));
        assert!(v.apply(hs, hseen));
    }

    #[test]
    fn a_copy_that_was_not_sent_does_not_block_the_other_side() {
        let (mut h, mut v) = (Order::new(true), Order::new(false));
        // The host's copy was too large to send: the viewer never hears of it.
        h.local_copy();
        h.unsent();
        let (s, seen) = v.local_copy();
        assert!(h.apply(s, seen));
    }

    #[test]
    fn only_the_newest_remote_copy_is_applied() {
        let mut v = Order::new(false);
        v.heard(1);
        v.heard(2);
        assert!(!v.wanted(1));
        assert!(!v.apply(1, 0));
        assert!(v.apply(2, 0));
        assert!(!v.apply(2, 0));
    }
}
