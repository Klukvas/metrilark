//! The exports bucket and the journal as verifying sees them: the bucket
//! lists what the test put, the journal answers a fixed count.
use metrilark_processing::deletion::journal::PurgeScope;
use metrilark_processing::deletion::steps::StepFuture;
use metrilark_processing::deletion::verify::journal::JournalRows;
use metrilark_storage::export_store::{
    ExportBody, ExportObjectKey, ExportObjects, ExportPrefix, ExportStoreError, StoreFuture,
    StoredObject,
};
use std::ops::Range;
use std::sync::Mutex;

#[derive(Debug, Default)]
pub struct Bucket {
    keys: Mutex<Vec<String>>,
}

impl Bucket {
    pub fn insert(&self, key: &ExportObjectKey) {
        self.keys
            .lock()
            .expect("keys")
            .push(key.as_str().to_owned());
    }
}

impl ExportObjects for Bucket {
    fn put<'a>(&'a self, key: &'a ExportObjectKey, _body: ExportBody) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            self.insert(key);
            Ok(())
        })
    }
    fn get_range<'a>(
        &'a self,
        _key: &'a ExportObjectKey,
        _range: Range<u64>,
    ) -> StoreFuture<'a, Vec<u8>> {
        Box::pin(async { Err(ExportStoreError::NotFound) })
    }
    fn list<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, Vec<StoredObject>> {
        Box::pin(async move {
            Ok(self
                .keys
                .lock()
                .expect("keys")
                .iter()
                .filter(|key| prefix.contains(key))
                .map(|key| StoredObject {
                    key: key.clone(),
                    size: 1,
                })
                .collect())
        })
    }
    fn delete<'a>(&'a self, key: &'a ExportObjectKey) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            self.keys
                .lock()
                .expect("keys")
                .retain(|kept| kept != key.as_str());
            Ok(())
        })
    }
    fn delete_prefix<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, usize> {
        Box::pin(async move {
            let mut keys = self.keys.lock().expect("keys");
            let before = keys.len();
            keys.retain(|key| !prefix.contains(key));
            Ok(before - keys.len())
        })
    }
}

pub struct Journal(pub i64);

impl JournalRows for Journal {
    fn remaining<'a>(&'a self, _scope: &'a PurgeScope) -> StepFuture<'a, Option<i64>> {
        Box::pin(async move { Ok(Some(self.0)) })
    }
}
