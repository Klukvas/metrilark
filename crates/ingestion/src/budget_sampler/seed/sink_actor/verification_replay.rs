//! Validate the stream of parts returned by VerificationBody::next_page
//! against an independently pinned envelope. Both section seals have a
//! unique encoding and are included in the original file digest.
use super::{Closed, DigestState, Part, Record, Section, validate};
use crate::budget_sampler::seed::{Envelope, MAX_FILE_BYTES};

pub struct PairReplay {
    expected: Envelope,
    digest: DigestState,
    section: Section,
    left: u64,
}

impl std::fmt::Debug for PairReplay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairReplay").finish_non_exhaustive()
    }
}

impl PairReplay {
    pub fn new(expected: &Envelope) -> Result<Self, Closed> {
        validate(&expected.binding, expected.cursor)?;
        if expected.byte_count > MAX_FILE_BYTES
            || expected.row_count > expected.byte_count
            || expected.row_count < 6
            || expected.sha256 == [0; 32]
        {
            return Err(Closed::Envelope);
        }
        Ok(Self {
            expected: expected.clone(),
            digest: DigestState::default(),
            section: Section::default(),
            left: expected.row_count - 2,
        })
    }

    fn seal(&mut self) -> Result<(), Closed> {
        let b = &self.expected.binding;
        let c = self.expected.cursor;
        let env = self.section.digest.envelope(b.clone(), c);
        let seal = Record::VerificationSeal {
            rows: env.row_count,
            digest: env.sha256,
        };
        self.section.push(&seal, b, c)?;
        self.digest.add(&seal)
    }

    pub fn push(&mut self, part: &Part) -> Result<(), Closed> {
        self.left = self.left.checked_sub(1).ok_or(Closed::Envelope)?;
        if matches!(part, Part::Journal { .. } | Part::PromotedJournal { .. }) {
            if self.section.journal {
                return Err(Closed::Conflict);
            }
            self.seal()?;
            self.section = Section {
                journal: true,
                ..Default::default()
            };
        }
        let record = Record::VerificationPart {
            part: Box::new(part.clone()),
        };
        self.section
            .push(&record, &self.expected.binding, self.expected.cursor)?;
        self.digest.add(&record)
    }

    pub fn finish(mut self) -> Result<(), Closed> {
        if self.left != 0 || !self.section.journal {
            return Err(Closed::Partial);
        }
        self.seal()?;
        if self
            .digest
            .envelope(self.expected.binding.clone(), self.expected.cursor)
            != self.expected
        {
            return Err(Closed::Conflict);
        }
        Ok(())
    }
}
