//! Export files (ticket 4-06 S10): the CSV cells, the files of the archive
//! from the report answers, and the stored zip. The job that runs the
//! reports and encrypts the archive is S11's.

pub mod archive;
pub mod compose;
pub mod csv;
pub mod metric;

#[cfg(test)]
mod fixtures;

pub use archive::{ArchiveError, MAX_ARCHIVE_BYTES, archive_size, write_archive};
pub use compose::{
    BREAKDOWN_LIMIT, ComposeError, Dataset, EXPORT_METRICS, ExportJob, ReportAnswers,
    breakdown_file_name, compose,
};
pub use csv::{Cell, CsvFile};
