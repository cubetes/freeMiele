//! One picture of an appliance, whatever the brand. Brands map their own data onto it.

use std::fmt;

/// An appliance's serial number. It never shows up in logs, so `Debug` hides it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ApplianceId(pub String);

impl fmt::Debug for ApplianceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApplianceId(…)")
    }
}

/// Which brand an appliance belongs to, e.g. "miele".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BrandId(pub &'static str);

/// A brand's own key for a programme, e.g. a drink: a number for Miele, a text for Home Connect.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProgrammeKey(pub String);

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    CoffeeMachine,
    Washer,
    Dryer,
    WasherDryer,
    Dishwasher,
    Oven,
    Fridge,
    Other(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Off,
    Ready,
    Scheduled {
        starts_in_minutes: u32,
    },
    Running {
        programme: Option<String>,
        phase: Option<String>,
        minutes_left: Option<u32>,
        percent: Option<u8>,
    },
    Paused,
    Finished,
    NeedsAttention {
        reason: Option<String>,
    },
    Fault {
        text: Option<String>,
    },
    NotConnected,
}

impl Status {
    /// The colour family of the app cards: "ready", "running", "attention", "fault" or "off".
    pub fn tone(&self) -> &'static str {
        match self {
            Status::Off | Status::NotConnected => "off",
            Status::Running { .. } => "running",
            Status::NeedsAttention { .. } => "attention",
            Status::Fault { .. } => "fault",
            Status::Ready | Status::Scheduled { .. } | Status::Paused | Status::Finished => "ready",
        }
    }
}

/// An appliance at one moment.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub id: ApplianceId,
    pub brand: BrandId,
    pub kind: Kind,
    pub model: String,
    pub name: String,
    pub status: Status,
    /// The brand's own one-line text.
    pub line: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appliance_id_debug_hides_the_serial() {
        let shown = format!("{:?}", ApplianceId("000123456789".into()));
        assert!(!shown.chars().any(|c| c.is_ascii_digit()), "{shown}");
    }

    #[test]
    fn tone_matches_design_states() {
        let running = Status::Running {
            programme: None,
            phase: None,
            minutes_left: None,
            percent: None,
        };
        assert_eq!(Status::Off.tone(), "off");
        assert_eq!(Status::NotConnected.tone(), "off");
        assert_eq!(running.tone(), "running");
        assert_eq!(Status::NeedsAttention { reason: None }.tone(), "attention");
        assert_eq!(Status::Fault { text: None }.tone(), "fault");
        assert_eq!(Status::Ready.tone(), "ready");
        assert_eq!(
            Status::Scheduled {
                starts_in_minutes: 5
            }
            .tone(),
            "ready"
        );
        assert_eq!(Status::Paused.tone(), "ready");
        assert_eq!(Status::Finished.tone(), "ready");
    }
}
