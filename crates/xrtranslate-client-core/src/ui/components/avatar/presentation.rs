//! Bounded render-time sampling of the single companion owner's animation.
use super::{Appearance, Motion, Pose, Speech};
use std::time::Instant;

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Presentation {
    #[serde(default)]
    pub appearance: Appearance,
    pub pose: Pose,
    pub speech: Speech,
    pub clock: f64,
    pub visible: bool,
    #[serde(default)]
    pub motion: Option<Motion>,
}

const MAX_EXTRAPOLATION: f64 = 2.5;
const STEP_SECONDS: f64 = 1.0 / 30.0;

impl Presentation {
    fn sample_at(&self, clock: f64) -> Self {
        let mut frame = self.clone();
        if !self.visible {
            frame.speech = Speech::default();
        } else if let Some(motion) = &self.motion {
            let target_clock = clock.clamp(self.clock, self.clock + MAX_EXTRAPOLATION);
            let mut motion = motion.clone();
            let mut current = self.clock;
            if target_clock <= current {
                let mouth = frame.speech.advance(current);
                frame.pose = motion.sample_step(current, mouth);
            } else {
                while current < target_clock {
                    current = (current + STEP_SECONDS).min(target_clock);
                    let mouth = frame.speech.advance(current);
                    frame.pose = motion.sample_step(current, mouth);
                }
            }
            frame.clock = target_clock;
        }
        frame
    }
}

/// A receiver clock, not another animator or dialogue owner. Repeated paints
/// never restart its origin; stale packets stop extrapolating after 2.5 s.
#[derive(Default)]
pub struct PresentationSampler {
    received: Option<(Presentation, Instant)>,
    clock: Option<f64>,
}

impl PresentationSampler {
    pub fn sample(&mut self, source: &Presentation) -> Presentation {
        self.sample_at(source, Instant::now())
    }

    fn sample_at(&mut self, source: &Presentation, now: Instant) -> Presentation {
        let received = self.received.get_or_insert_with(|| (source.clone(), now));
        if source.clock < received.0.clock || source.visible != received.0.visible {
            self.clock = None;
        }
        if received.0 != *source {
            *received = (source.clone(), now);
        }
        // A delayed owner packet must not retract letters or resurrect a bubble
        // that already finished at the receiver's bounded presentation time.
        let clock = source.clock + now.saturating_duration_since(received.1).as_secs_f64();
        let frame = source.sample_at(clock.max(self.clock.unwrap_or(source.clock)));
        self.clock = source.visible.then_some(frame.clock);
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::components::avatar::{Expression, Gaze};
    use std::time::Duration;

    #[test]
    fn sampler_extrapolates_smoothly_across_throttled_owner_updates_and_caps_stale_packets() {
        let mut motion = Motion::default();
        let mut speech = Speech::default();
        speech.say("Hello floating companion!", 1.0);
        let mouth = speech.advance(1.0);
        let pose = motion.advance(1.0, Expression::Happy, Gaze::default(), mouth);
        let source = Presentation {
            pose,
            speech,
            clock: 1.0,
            visible: true,
            motion: Some(motion),
            ..Presentation::default()
        };

        let origin = Instant::now();
        let mut sampler = PresentationSampler::default();
        let t0 = sampler.sample_at(&source, origin);
        assert_eq!(t0.clock, 1.0);

        // Even when the occluded/minimized host window takes 900 ms between ticks,
        // local sampling keeps advancing speech and blinks smoothly past 200 ms.
        let t_mid = sampler.sample_at(&source, origin + Duration::from_millis(350));
        let t_late = sampler.sample_at(&source, origin + Duration::from_millis(900));
        assert!((t_mid.clock - 1.35).abs() < 1e-6);
        assert!((t_late.clock - 1.90).abs() < 1e-6);
        assert!(
            !t_late.speech.finished(t_late.clock),
            "speech continues typing across throttled owner ticks"
        );

        // Blink window around 2.45 s animates smoothly during extrapolation.
        let t_blink = sampler.sample_at(&source, origin + Duration::from_millis(1480));
        assert!(t_blink.pose.blink > 0.1);

        // Truly stale packets stop extrapolating after MAX_EXTRAPOLATION (2.5 s).
        let t_stale = sampler.sample_at(&source, origin + Duration::from_secs(5));
        assert!((t_stale.clock - (1.0 + MAX_EXTRAPOLATION)).abs() < 1e-6);
    }
}
