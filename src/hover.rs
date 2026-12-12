use std::time::{Duration, Instant};

use crate::animation::ShapeState;
use crate::geometry::island_distance;

pub(crate) const HOVER_GRACE_MILLISECONDS: u32 = 160;
pub(crate) const HOVER_RECHECK_MILLISECONDS: u32 = 200;
/// How long the pointer must rest on the closed island before hover
/// expands it; passing over it on the way elsewhere leaves it closed.
pub(crate) const HOVER_DWELL_MILLISECONDS: u32 = 200;

pub(crate) fn pointer_inside_shape(
    canvas_size: (u32, u32),
    state: ShapeState,
    top_margin: f32,
    x: f32,
    y: f32,
    attached: bool,
) -> bool {
    let center = (canvas_size.0 as f32 * 0.5, top_margin + state.height * 0.5);
    island_distance(x, y, state, center, attached) < 0.5
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoverCommand {
    None,
    Expand,
    ArmDwell,
    CancelDwell,
    CancelGrace,
    ArmGrace,
    Collapse,
}

#[derive(Debug, Default)]
pub(crate) struct HoverTracker {
    expanded: bool,
    grace_armed: bool,
    dwell_since: Option<Instant>,
    /// After an external collapse (Escape, a menu, a resume) the pointer
    /// must leave before hover can reopen the island, so a pointer resting
    /// over the closed island cannot pop it straight back open.
    blocked: bool,
    /// A launch-activation expansion stays open until the pointer has
    /// visited and left: without it, the first hover poll (pointer
    /// elsewhere, the usual relaunch case) would arm grace and collapse
    /// the panel mid-animation, before the user can reach it.
    pinned: bool,
    pin_seen_inside: bool,
}

impl HoverTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn synchronize(&mut self, expanded: bool) {
        if expanded {
            self.blocked = false;
        } else if self.expanded {
            self.blocked = true;
            self.pinned = false;
            self.pin_seen_inside = false;
        }
        self.expanded = expanded;
        self.grace_armed = false;
        self.dwell_since = None;
    }

    /// Pins the current expansion against hover-driven collapse until
    /// the pointer has been inside and leaves again. Used for
    /// launch-activation, where the pointer is normally elsewhere.
    pub fn pin(&mut self) {
        self.pinned = true;
        self.pin_seen_inside = false;
    }

    pub fn pointer_moved(&mut self, inside_shape: bool, now: Instant) -> HoverCommand {
        if inside_shape {
            if self.grace_armed {
                self.grace_armed = false;
                self.dwell_since = None;
                HoverCommand::CancelGrace
            } else if self.pinned {
                self.pin_seen_inside = true;
                HoverCommand::None
            } else if self.expanded || self.blocked {
                HoverCommand::None
            } else {
                match self.dwell_since {
                    None => {
                        self.dwell_since = Some(now);
                        HoverCommand::ArmDwell
                    }
                    Some(since)
                        if now.duration_since(since)
                            >= Duration::from_millis(u64::from(HOVER_DWELL_MILLISECONDS)) =>
                    {
                        self.dwell_since = None;
                        self.expanded = true;
                        HoverCommand::Expand
                    }
                    // The dwell timer is already armed; returning ArmDwell
                    // again would re-arm (reset) it on every mouse move and
                    // postpone expansion until the pointer fully stops.
                    Some(_) => HoverCommand::None,
                }
            }
        } else {
            self.blocked = false;
            if self.pinned && !self.pin_seen_inside {
                // Activation pin: the pointer has not visited yet, so an
                // outside poll must not arm grace against the expansion.
                self.dwell_since = None;
                return HoverCommand::None;
            }
            if self.pinned {
                // The visit happened and the pointer left: the pin has
                // done its job, normal grace takes over from here.
                self.pinned = false;
                self.pin_seen_inside = false;
            }
            let dwell_pending = self.dwell_since.take().is_some();
            if self.expanded && !self.grace_armed {
                self.grace_armed = true;
                HoverCommand::ArmGrace
            } else if dwell_pending && !self.expanded {
                HoverCommand::CancelDwell
            } else {
                HoverCommand::None
            }
        }
    }

    pub fn grace_expired(&mut self, inside_shape: bool) -> HoverCommand {
        if !self.grace_armed {
            return HoverCommand::None;
        }
        self.grace_armed = false;
        if inside_shape || !self.expanded || self.pinned {
            return HoverCommand::None;
        }
        self.expanded = false;
        HoverCommand::Collapse
    }
}

#[cfg(test)]
mod tests {
    use super::{HOVER_DWELL_MILLISECONDS, HoverCommand, HoverTracker, pointer_inside_shape};
    use std::time::{Duration, Instant};

    fn expand(hover: &mut HoverTracker, at: Instant) -> HoverCommand {
        assert_eq!(hover.pointer_moved(true, at), HoverCommand::ArmDwell);
        hover.pointer_moved(
            true,
            at + Duration::from_millis(u64::from(HOVER_DWELL_MILLISECONDS)),
        )
    }
    use crate::animation::{COMPACT, EXPANDED};

    const CANVAS: (u32, u32) = (512, 224);
    const TOP_MARGIN: f32 = 12.0;

    #[test]
    fn restored_expanded_panel_rearms_collapse_after_external_timer_cancellation() {
        let mut hover = HoverTracker::new();
        let at = Instant::now();
        assert_eq!(expand(&mut hover, at), HoverCommand::Expand);
        assert_eq!(hover.pointer_moved(false, at), HoverCommand::ArmGrace);
        hover.synchronize(true);
        assert_eq!(hover.pointer_moved(false, at), HoverCommand::ArmGrace);
        assert_eq!(hover.grace_expired(false), HoverCommand::Collapse);

        // A shortcut or context action can expand geometry without pointer entry.
        hover.synchronize(true);
        assert_eq!(hover.pointer_moved(false, at), HoverCommand::ArmGrace);
        assert_eq!(hover.grace_expired(false), HoverCommand::Collapse);
    }

    #[test]
    fn compact_hit_test_matches_the_capsule_body_not_the_shadow() {
        let center = (CANVAS.0 as f32 / 2.0, TOP_MARGIN + COMPACT.height / 2.0);
        assert!(pointer_inside_shape(
            CANVAS, COMPACT, TOP_MARGIN, center.0, center.1, false
        ));
        assert!(pointer_inside_shape(
            CANVAS,
            COMPACT,
            TOP_MARGIN,
            center.0 + COMPACT.width / 2.0,
            center.1,
            false
        ));
        assert!(!pointer_inside_shape(
            CANVAS,
            COMPACT,
            TOP_MARGIN,
            center.0 + COMPACT.width / 2.0 + 4.0,
            center.1,
            false
        ));
        assert!(!pointer_inside_shape(
            CANVAS,
            COMPACT,
            TOP_MARGIN,
            center.0,
            center.1 + COMPACT.height / 2.0 + 4.0,
            false
        ));
    }

    #[test]
    fn expanded_hit_test_uses_the_full_panel() {
        let center = (CANVAS.0 as f32 / 2.0, TOP_MARGIN + EXPANDED.height / 2.0);
        assert!(pointer_inside_shape(
            CANVAS, EXPANDED, TOP_MARGIN, center.0, center.1, false
        ));
        assert!(pointer_inside_shape(
            CANVAS,
            EXPANDED,
            TOP_MARGIN,
            center.0 + EXPANDED.width / 2.0 - 1.0,
            center.1,
            false
        ));
        assert!(!pointer_inside_shape(
            CANVAS,
            EXPANDED,
            TOP_MARGIN,
            center.0 + EXPANDED.width / 2.0 + 4.0,
            center.1,
            false
        ));
    }

    #[test]
    fn hit_test_scales_with_dpi() {
        let scale = 1.5_f32;
        let scaled = crate::animation::ShapeState {
            width: COMPACT.width * scale,
            height: COMPACT.height * scale,
            radius: COMPACT.radius * scale,
        };
        let canvas = (768, 336);
        let margin = TOP_MARGIN * scale;
        let center = (canvas.0 as f32 / 2.0, margin + scaled.height / 2.0);

        assert!(pointer_inside_shape(
            canvas, scaled, margin, center.0, center.1, false
        ));
        assert!(!pointer_inside_shape(
            canvas,
            scaled,
            margin,
            center.0 + scaled.width / 2.0 + 4.0,
            center.1,
            false
        ));
    }

    #[test]
    fn grace_period_is_long_enough_for_a_reentry() {
        assert_eq!(super::HOVER_GRACE_MILLISECONDS, 160);
    }

    #[test]
    fn pointer_entering_arms_dwell_then_expands_once() {
        let mut hover = HoverTracker::new();
        let at = Instant::now();
        assert_eq!(hover.pointer_moved(true, at), HoverCommand::ArmDwell);
        assert_eq!(
            hover.pointer_moved(true, at + Duration::from_millis(100)),
            HoverCommand::None,
            "further moves inside must not re-arm (reset) the dwell timer"
        );
        assert_eq!(
            hover.pointer_moved(
                true,
                at + Duration::from_millis(u64::from(HOVER_DWELL_MILLISECONDS))
            ),
            HoverCommand::Expand
        );
        assert_eq!(
            hover.pointer_moved(true, at + Duration::from_millis(400)),
            HoverCommand::None
        );
    }

    #[test]
    fn leaving_during_dwell_cancels_it() {
        let mut hover = HoverTracker::new();
        let at = Instant::now();
        assert_eq!(hover.pointer_moved(true, at), HoverCommand::ArmDwell);
        assert_eq!(
            hover.pointer_moved(false, at + Duration::from_millis(50)),
            HoverCommand::CancelDwell
        );
        // The dwell restarts from the new entry, not from the first one.
        let reentered = at + Duration::from_millis(300);
        assert_eq!(hover.pointer_moved(true, reentered), HoverCommand::ArmDwell);
        assert_eq!(
            hover.pointer_moved(true, reentered + Duration::from_millis(150)),
            HoverCommand::None
        );
        assert_eq!(
            hover.pointer_moved(true, reentered + Duration::from_millis(200)),
            HoverCommand::Expand
        );
    }

    #[test]
    fn blocked_until_pointer_leaves_after_external_collapse() {
        let mut hover = HoverTracker::new();
        let at = Instant::now();
        assert_eq!(expand(&mut hover, at), HoverCommand::Expand);
        hover.synchronize(false);
        let later = at + Duration::from_secs(1);
        assert_eq!(hover.pointer_moved(true, later), HoverCommand::None);
        assert_eq!(hover.pointer_moved(false, later), HoverCommand::None);
        assert_eq!(expand(&mut hover, later), HoverCommand::Expand);
    }

    #[test]
    fn pinned_expansion_waits_for_a_real_visit() {
        let mut hover = HoverTracker::new();
        let at = Instant::now();
        hover.pin();
        hover.synchronize(true);
        // Pointer elsewhere (the relaunch case): no grace, no collapse.
        assert_eq!(hover.pointer_moved(false, at), HoverCommand::None);
        assert_eq!(hover.grace_expired(false), HoverCommand::None);
        // The pointer visits and leaves: grace resumes its normal role.
        assert_eq!(hover.pointer_moved(true, at), HoverCommand::None);
        assert_eq!(hover.pointer_moved(false, at), HoverCommand::ArmGrace);
        assert_eq!(hover.grace_expired(false), HoverCommand::Collapse);
    }

    #[test]
    fn leaving_arms_a_single_grace_period() {
        let mut hover = HoverTracker::new();
        let at = Instant::now();
        expand(&mut hover, at);
        assert_eq!(hover.pointer_moved(false, at), HoverCommand::ArmGrace);
        assert_eq!(hover.pointer_moved(false, at), HoverCommand::None);
    }

    #[test]
    fn reentering_cancels_the_grace_period_and_keeps_the_panel_open() {
        let mut hover = HoverTracker::new();
        let at = Instant::now();
        expand(&mut hover, at);
        hover.pointer_moved(false, at);

        assert_eq!(hover.pointer_moved(true, at), HoverCommand::CancelGrace);
        assert_eq!(hover.pointer_moved(true, at), HoverCommand::None);
        assert_eq!(hover.grace_expired(false), HoverCommand::None);
    }

    #[test]
    fn grace_expiry_collapses_only_when_still_outside() {
        let mut hover = HoverTracker::new();
        let at = Instant::now();
        expand(&mut hover, at);
        hover.pointer_moved(false, at);
        assert_eq!(hover.grace_expired(true), HoverCommand::None);

        hover.pointer_moved(false, at);
        assert_eq!(hover.grace_expired(false), HoverCommand::Collapse);
        assert_eq!(hover.pointer_moved(false, at), HoverCommand::None);
    }

    #[test]
    fn entering_after_a_collapse_expands_again() {
        let mut hover = HoverTracker::new();
        let at = Instant::now();
        expand(&mut hover, at);
        hover.pointer_moved(false, at);
        hover.grace_expired(false);

        assert_eq!(expand(&mut hover, at), HoverCommand::Expand);
    }
}
