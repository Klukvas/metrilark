//! The closed command line of the actor: exactly `<operation_id> <phase>`.
//! No option, path, shell or command argument exists.
use uuid::Uuid;

/// Fixed phases of the native actor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActorPhase {
    /// Primary, after DETACH, before DROP: independent completeness.
    PreDrop,
    /// Primary, after DROP COMMIT: ENOENT or a zero main-segment-0 tombstone.
    Primary,
    /// Standby, after replay of the fence: every path ENOENT.
    Standby,
    /// Primary, later: informational tombstone/checkpoint observation.
    Tombstone,
}

impl ActorPhase {
    pub const ALL: [Self; 4] = [Self::PreDrop, Self::Primary, Self::Standby, Self::Tombstone];

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|phase| phase.as_str() == text)
    }

    /// The argv spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreDrop => "pre-drop",
            Self::Primary => "primary",
            Self::Standby => "standby",
            Self::Tombstone => "tombstone",
        }
    }

    /// The fixed phase of `journal.readback_export`.
    pub const fn export_phase(self) -> &'static str {
        match self {
            Self::PreDrop => "pre_drop",
            Self::Primary => "primary",
            Self::Standby => "standby",
            Self::Tombstone => "tombstone",
        }
    }

    pub const fn on_standby(self) -> bool {
        matches!(self, Self::Standby)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub operation_id: Uuid,
    pub phase: ActorPhase,
}

/// argv without the program name. The UUID must be canonical lower case.
pub fn parse<I, S>(arguments: I) -> Option<Request>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let arguments: Vec<S> = arguments.into_iter().collect();
    let [operation, phase] = arguments.as_slice() else {
        return None;
    };
    let operation = operation.as_ref();
    let operation_id = Uuid::parse_str(operation).ok()?;
    if operation_id.hyphenated().to_string() != operation {
        return None;
    }
    Some(Request {
        operation_id,
        phase: ActorPhase::parse(phase.as_ref())?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OP: &str = "11111111-1111-4111-8111-111111111111";

    #[test]
    fn exactly_operation_and_fixed_phase() {
        for phase in ActorPhase::ALL {
            let request = parse([OP, phase.as_str()]).expect("valid");
            assert_eq!(request.phase, phase);
            assert_eq!(request.operation_id.to_string(), OP);
        }
    }

    #[test]
    fn every_other_shape_is_refused() {
        let upper = "AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA";
        assert!(parse([upper.to_lowercase().as_str(), "primary"]).is_some());
        let cases: Vec<Vec<&str>> = vec![
            vec![],
            vec![OP],
            vec![OP, "primary", "extra"],
            vec!["--config", "/tmp/x"],
            vec![OP, "pre_drop"],
            vec![OP, "/var/lib/postgresql"],
            vec![OP, "primary;sh"],
            vec![upper, "primary"],
            vec!["11111111111141118111111111111111", "primary"],
            vec!["../../etc/passwd", "primary"],
            vec!["--", OP],
        ];
        for case in cases {
            assert_eq!(parse(case.clone()), None, "{case:?}");
        }
    }
}
