//! Object keys of the `exports` bucket (4-06 D-13).
use super::ExportStoreError;
use uuid::Uuid;

const ROOT: &str = "exports/";
const SUFFIX: &str = ".age";

/// `exports/{organization}/{project}/{export}.age`: the `export.object_key`
/// value. Only these keys are written, so a prefix purge finds them all.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExportObjectKey(String);

impl ExportObjectKey {
    pub fn new(organization: Uuid, project: Uuid, export: Uuid) -> Self {
        Self(format!(
            "{}{export}{SUFFIX}",
            ExportPrefix::project(organization, project).as_str()
        ))
    }

    /// Reads `export.object_key` back; anything but the exact D-13 shape is
    /// refused, so a damaged row never addresses another entity's object.
    pub fn from_stored(value: &str) -> Result<Self, ExportStoreError> {
        let parts = value
            .strip_prefix(ROOT)
            .and_then(|rest| rest.strip_suffix(SUFFIX))
            .map(|rest| rest.split('/').collect::<Vec<_>>())
            .ok_or(ExportStoreError::Rejected)?;
        let ids = parts
            .iter()
            .map(|part| Uuid::try_parse(part).map_err(|_| ExportStoreError::Rejected))
            .collect::<Result<Vec<_>, _>>()?;
        match ids.as_slice() {
            [organization, project, export] => {
                let key = Self::new(*organization, *project, *export);
                // Uuid accepts other spellings (braces, upper case); the key
                // must be the one this module writes.
                if key.0 == value {
                    Ok(key)
                } else {
                    Err(ExportStoreError::Rejected)
                }
            }
            _ => Err(ExportStoreError::Rejected),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The prefix of one entity's exports; never empty and never the bucket root.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExportPrefix(String);

impl ExportPrefix {
    /// `exports/{organization}/`: every export of the organization's projects.
    pub fn organization(organization: Uuid) -> Self {
        Self(format!("{ROOT}{organization}/"))
    }

    /// `exports/{organization}/{project}/`.
    pub fn project(organization: Uuid, project: Uuid) -> Self {
        Self(format!("{ROOT}{organization}/{project}/"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn contains(&self, key: &str) -> bool {
        key.starts_with(&self.0)
    }
}
