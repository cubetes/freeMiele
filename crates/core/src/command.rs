//! One safety gate for every command: a brand checks a command before it can send it.

use crate::{ApplianceId, BrandId, ProgrammeKey};
use std::fmt;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// How a power or brew command ended, judged by what the machine reports, not by Miele's reply.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Done,
    /// Miele answered 5xx, but the machine did it.
    DoneDespiteServerError,
    /// Miele answered, but the machine never showed the change (e.g. empty water tank).
    NotConfirmed,
}

/// Something a person asked an appliance to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    PowerOn,
    PowerOff,
    /// Start a drink: the brand's key for the programme and the drink's name.
    Brew {
        programme: ProgrammeKey,
        name: String,
    },
}

/// Why a command was not sent, as a sentence for the person who asked.
#[derive(Debug, PartialEq)]
pub struct Refusal(pub String);

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

/// Proof that a command passed `allowed`. Only `send` can make one, so `transmit` cannot be
/// reached without the check.
pub struct Checked(());

/// An appliance brand. `allowed` may read, never act; `transmit` acts, and needs the proof.
/// A brand may be shared between threads, and every method takes `&self`. So a brand that must
/// refresh its tokens or spend a call budget keeps that state inside itself, behind a `Mutex`.
pub trait Brand: Send + Sync {
    fn id(&self) -> BrandId;
    fn allowed(&self, id: &ApplianceId, command: &Command) -> std::result::Result<(), Refusal>;
    fn transmit(&self, id: &ApplianceId, command: &Command, proof: Checked) -> Result<Outcome>;
}

/// The one way to send a command: check it, and only send it if the brand allows it now.
pub fn send(brand: &dyn Brand, id: &ApplianceId, command: Command) -> Result<Outcome> {
    brand.allowed(id, &command)?;
    brand.transmit(id, &command, Checked(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A brand that never talks to a machine: it refuses or records.
    struct FakeBrand {
        refuse: Option<String>,
        transmitted: Mutex<Vec<Command>>,
    }

    impl Brand for FakeBrand {
        fn id(&self) -> BrandId {
            BrandId("fake")
        }
        fn allowed(&self, _: &ApplianceId, _: &Command) -> std::result::Result<(), Refusal> {
            match &self.refuse {
                Some(why) => Err(Refusal(why.clone())),
                None => Ok(()),
            }
        }
        fn transmit(&self, _: &ApplianceId, command: &Command, _: Checked) -> Result<Outcome> {
            self.transmitted.lock().unwrap().push(command.clone());
            Ok(Outcome::Done)
        }
    }

    fn id() -> ApplianceId {
        ApplianceId("000000000000".into())
    }

    #[test]
    fn refused_command_is_never_transmitted() {
        let brand = FakeBrand {
            refuse: Some("Not now.".into()),
            transmitted: Mutex::new(Vec::new()),
        };
        let command = Command::Brew {
            programme: ProgrammeKey("24012".into()),
            name: "Flat white".into(),
        };
        let e = send(&brand, &id(), command).unwrap_err();
        assert_eq!(e.to_string(), "Not now.");
        assert_eq!(
            e.downcast_ref::<Refusal>(),
            Some(&Refusal("Not now.".into()))
        );
        assert!(brand.transmitted.lock().unwrap().is_empty());
    }

    #[test]
    fn allowed_command_is_transmitted_once() {
        let brand = FakeBrand {
            refuse: None,
            transmitted: Mutex::new(Vec::new()),
        };
        assert_eq!(
            send(&brand, &id(), Command::PowerOn).unwrap(),
            Outcome::Done
        );
        assert_eq!(*brand.transmitted.lock().unwrap(), [Command::PowerOn]);
    }
}
