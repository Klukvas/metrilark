//! Goal / funnel StepMatch validation and limits (OpenAPI Goal*/Funnel*, 3-05 S2).
use crate::event_name::event_name_ok;
use crate::project::Validation;

pub const GOAL_LIMIT: usize = 100;
pub const FUNNEL_LIMIT: usize = 50;
pub const NAME_MAX_CHARS: usize = 100;
pub const FUNNEL_STEPS_MIN: usize = 2;
pub const FUNNEL_STEPS_MAX: usize = 8;
/// Registry names offered by the goal/funnel editor (ADR-0006 п. 8: top-1000;
/// a name outside them is still typed in by hand).
pub const EVENT_NAME_SUGGESTIONS: i64 = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepKind {
    Pageview,
    Event,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceClass {
    PublicBrowser,
    TrustedServer,
}

impl SourceClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PublicBrowser => "public_browser",
            Self::TrustedServer => "trusted_server",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "public_browser" => Some(Self::PublicBrowser),
            "trusted_server" => Some(Self::TrustedServer),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepMatch {
    pub kind: StepKind,
    pub path: Option<String>,
    pub name: Option<String>,
    pub source_class: Option<SourceClass>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FunnelWindow {
    #[default]
    Visit,
    OneHour,
    SixHours,
    Day,
}

impl FunnelWindow {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Visit => "visit",
            Self::OneHour => "1h",
            Self::SixHours => "6h",
            Self::Day => "day",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "visit" => Some(Self::Visit),
            "1h" => Some(Self::OneHour),
            "6h" => Some(Self::SixHours),
            "day" => Some(Self::Day),
            _ => None,
        }
    }
}

impl StepMatch {
    pub fn is_trusted_server(&self) -> bool {
        matches!(self.kind, StepKind::Event)
            && matches!(self.source_class, Some(SourceClass::TrustedServer))
    }

    pub fn validate(&self, path: &str) -> Result<(), Validation> {
        match self.kind {
            StepKind::Pageview => {
                if self.name.is_some() {
                    return Err(Validation {
                        path: format!("{path}/name"),
                        code: "invalid_format",
                    });
                }
                if self.source_class.is_some() {
                    return Err(Validation {
                        path: format!("{path}/source_class"),
                        code: "invalid_format",
                    });
                }
                let Some(raw) = self.path.as_deref() else {
                    return Err(Validation {
                        path: format!("{path}/path"),
                        code: "required",
                    });
                };
                if !raw.starts_with('/') || !(1..=512).contains(&raw.len()) {
                    return Err(Validation {
                        path: format!("{path}/path"),
                        code: "invalid_format",
                    });
                }
            }
            StepKind::Event => {
                if self.path.is_some() {
                    return Err(Validation {
                        path: format!("{path}/path"),
                        code: "invalid_format",
                    });
                }
                let Some(name) = self.name.as_deref() else {
                    return Err(Validation {
                        path: format!("{path}/name"),
                        code: "required",
                    });
                };
                if name == "pageview" || !event_name_ok(name) {
                    return Err(Validation {
                        path: format!("{path}/name"),
                        code: "invalid_format",
                    });
                }
            }
        }
        Ok(())
    }
}

fn validate_name(name: &str, path: &str) -> Result<(), Validation> {
    let chars = name.chars().count();
    if chars == 0 {
        return Err(Validation {
            path: path.into(),
            code: "required",
        });
    }
    if chars > NAME_MAX_CHARS {
        return Err(Validation {
            path: path.into(),
            code: "too_long",
        });
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct GoalInput {
    pub name: String,
    pub match_: StepMatch,
}

impl GoalInput {
    pub fn validate(&self) -> Result<(), Validation> {
        validate_name(&self.name, "/name")?;
        self.match_.validate("/match")?;
        // Property-key steps are not expressible in StepMatch (v1); probable-
        // identifier property keys therefore cannot be saved on a goal.
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct FunnelInput {
    pub name: String,
    pub steps: Vec<StepMatch>,
    pub window: FunnelWindow,
}

impl FunnelInput {
    pub fn validate(&self) -> Result<(), Validation> {
        validate_name(&self.name, "/name")?;
        let n = self.steps.len();
        if !(FUNNEL_STEPS_MIN..=FUNNEL_STEPS_MAX).contains(&n) {
            return Err(Validation {
                path: "/steps".into(),
                code: if n < FUNNEL_STEPS_MIN {
                    "invalid_format"
                } else {
                    "too_long"
                },
            });
        }
        for (i, step) in self.steps.iter().enumerate() {
            let path = format!("/steps/{i}");
            step.validate(&path)?;
            if step.is_trusted_server() {
                return Err(Validation {
                    path: format!("{path}/source_class"),
                    code: "invalid_format",
                });
            }
        }
        // Probable-identifier property keys are not expressible in StepMatch
        // (v1 path/event only); save-time ban is structural. Re-check on report
        // query lands in S4 for filters.
        Ok(())
    }
}

/// Pure primary-goal rules once the goal row is loaded in the same transaction.
/// `same_project` is false when the goal is missing or belongs to another project.
pub fn validate_primary_goal_candidate(
    same_project: bool,
    trusted_server: bool,
) -> Result<(), Validation> {
    if !same_project {
        return Err(Validation {
            path: "/primary_goal_id".into(),
            code: "not_found",
        });
    }
    if trusted_server {
        return Err(Validation {
            path: "/primary_goal_id".into(),
            code: "no_visitor_identity",
        });
    }
    Ok(())
}

/// Patch of `validate_project_patch` for S2: non-null primary_goal_id is allowed
/// at the pure layer; storage resolves existence / same-project / server.
pub fn validate_project_patch_fields(
    name: Option<&str>,
    timezone: Option<&str>,
    has_goal: bool,
) -> Result<(), Validation> {
    if name.is_none() && timezone.is_none() && !has_goal {
        return Err(Validation {
            path: "/".into(),
            code: "required",
        });
    }
    if let Some(name) = name {
        validate_name(name, "/name")?;
    }
    if let Some(zone) = timezone {
        crate::project::canonical_timezone(zone)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_match_pageview_and_event_shapes() {
        let page = StepMatch {
            kind: StepKind::Pageview,
            path: Some("/pricing".into()),
            name: None,
            source_class: None,
        };
        assert!(page.validate("/match").is_ok());
        let event = StepMatch {
            kind: StepKind::Event,
            path: None,
            name: Some("signup".into()),
            source_class: Some(SourceClass::TrustedServer),
        };
        assert!(event.validate("/match").is_ok());
        assert!(event.is_trusted_server());
    }

    #[test]
    fn funnel_rejects_trusted_server_step() {
        let input = FunnelInput {
            name: "Checkout".into(),
            steps: vec![
                StepMatch {
                    kind: StepKind::Pageview,
                    path: Some("/a".into()),
                    name: None,
                    source_class: None,
                },
                StepMatch {
                    kind: StepKind::Event,
                    path: None,
                    name: Some("pay".into()),
                    source_class: Some(SourceClass::TrustedServer),
                },
            ],
            window: FunnelWindow::Visit,
        };
        let err = input.validate().expect_err("server step");
        assert_eq!(err.path, "/steps/1/source_class");
    }

    #[test]
    fn primary_goal_rules() {
        assert_eq!(
            validate_primary_goal_candidate(false, false)
                .unwrap_err()
                .code,
            "not_found"
        );
        assert_eq!(
            validate_primary_goal_candidate(true, true)
                .unwrap_err()
                .code,
            "no_visitor_identity"
        );
        assert!(validate_primary_goal_candidate(true, false).is_ok());
    }
}
