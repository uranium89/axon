//! Portable frontend review progress. This is a display/action guard,
//! not an authorization grant: the trusted editor/agent must still
//! validate exact digest, current revision, context and permission.
use axon_platform::ContentHash;
use std::ops::Range;

/// One digest-bound review's contiguous visible units and one-use decision.
///
/// A frontend binds the exact reviewed digest and its laid-out unit count,
/// marks only units actually displayed, and invalidates layout on reflow
/// (even when the count is unchanged). The same review's decision latch
/// survives reflow/redraw. Explicit turn cleanup or a new digest resets it.
#[derive(Debug, Default)]
pub struct ReviewCoverage {
    digest: Option<ContentHash>,
    total: Option<usize>,
    seen_until: usize,
    decided: bool,
}

impl ReviewCoverage {
    pub fn digest(&self) -> Option<ContentHash> {
        self.digest
    }

    pub fn seen_until(&self) -> usize {
        self.seen_until
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn invalidate_layout(&mut self) {
        self.total = None;
        self.seen_until = 0;
        // Do not resurrect an already submitted/refused decision.
    }

    pub fn bind(&mut self, digest: ContentHash, total: usize) {
        if self.digest != Some(digest) {
            self.reset();
            self.digest = Some(digest);
        }
        if self.total != Some(total) {
            self.invalidate_layout();
            self.total = Some(total);
        }
    }

    /// Extend only contiguous, bounded, nonempty displayed coverage.
    pub fn mark_visible(&mut self, visible: Range<usize>) {
        if !self.decided
            && self.total.is_some_and(|total| visible.end <= total)
            && visible.start < visible.end
            && visible.start <= self.seen_until
        {
            self.seen_until = self.seen_until.max(visible.end);
        }
    }

    pub fn decided(&self, digest: ContentHash) -> bool {
        self.digest == Some(digest) && self.decided
    }

    pub fn can_approve(&self, digest: ContentHash) -> bool {
        self.digest == Some(digest)
            && !self.decided
            && self
                .total
                .is_some_and(|total| total != 0 && self.seen_until >= total)
    }

    /// Consume before dispatch, even if the host subsequently refuses.
    pub fn consume_approval(&mut self, digest: ContentHash) -> bool {
        if !self.can_approve(digest) {
            return false;
        }
        self.decided = true;
        true
    }

    /// Refusal is always available, including before layout/complete review.
    /// Record it immediately so the same stale view cannot subsequently approve.
    pub fn mark_refused(&mut self, digest: ContentHash) -> bool {
        if self.digest.is_some_and(|current| current != digest) {
            // A stale refusal is not a new trusted review binding.
            return false;
        }
        self.digest = Some(digest);
        self.decided = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_layout_and_contiguous_progress_are_required() {
        let a = ContentHash::compute(b"a");
        let b = ContentHash::compute(b"b");
        let mut coverage = ReviewCoverage::default();
        coverage.bind(a, 0);
        assert!(!coverage.can_approve(a));
        coverage.bind(a, 10);
        coverage.mark_visible(8..10);
        coverage.mark_visible(0..11);
        assert_eq!(coverage.seen_until(), 0);
        coverage.mark_visible(0..4);
        coverage.mark_visible(6..10);
        assert_eq!(coverage.seen_until(), 4);
        coverage.mark_visible(3..8);
        coverage.mark_visible(8..10);
        assert!(coverage.can_approve(a));
        assert!(!coverage.can_approve(b));
        coverage.invalidate_layout();
        coverage.bind(a, 10);
        assert!(
            !coverage.can_approve(a),
            "same count reflow still invalidates"
        );
        coverage.mark_visible(0..10);
        coverage.bind(a, 11);
        assert!(!coverage.can_approve(a), "changed unit count invalidates");
        coverage.bind(b, 1);
        assert!(!coverage.can_approve(b));
        coverage.mark_visible(0..1);
        assert!(coverage.can_approve(b));
    }

    #[test]
    fn one_use_survives_repaint_resize_and_refusal_before_layout() {
        let a = ContentHash::compute(b"a");
        let b = ContentHash::compute(b"b");
        let mut coverage = ReviewCoverage::default();
        coverage.bind(a, 1);
        coverage.mark_visible(0..1);
        assert!(coverage.consume_approval(a));
        assert!(!coverage.consume_approval(a));
        coverage.invalidate_layout();
        coverage.bind(a, 2);
        coverage.mark_visible(0..2);
        assert!(coverage.decided(a));
        assert!(!coverage.can_approve(a));
        assert!(
            !coverage.mark_refused(b),
            "stale decision cannot replace current digest"
        );
        assert!(coverage.decided(a));
        coverage.reset();
        assert!(coverage.mark_refused(b));
        coverage.bind(b, 1);
        coverage.mark_visible(0..1);
        assert!(coverage.decided(b));
        assert!(!coverage.consume_approval(b));
        coverage.reset();
        coverage.bind(b, 1);
        coverage.mark_visible(0..1);
        assert!(coverage.consume_approval(b));
    }
}
