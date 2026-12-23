//! Private companion to the held source. Files are fixed names relative
//! to the actor's operation directory. No path crosses a service boundary.
use super::{
    AtFlags, Closed, File, LIMIT, MAX_STORE_BYTES, Origin, SeedStore, Uuid, create, failure, fs,
    io_closed, read_file,
};
use crate::budget_sampler::seed::sink_actor::gap::{Prearchive, ReceiptRef};

const RESERVE: &str = "prearchive.reserve";
const TEMP: &str = ".prearchive.tmp";
const BODY: &str = "prearchive.body";

fn read(dir: &File, op: Uuid, target: Origin) -> Result<Option<Prearchive>, Closed> {
    let reserve = read_file(dir, RESERVE, 32)?;
    if read_file(dir, TEMP, LIMIT)?.is_some() {
        return Err(Closed::Partial);
    }
    let bytes = read_file(dir, BODY, LIMIT)?;
    let (pin, body) = match (reserve, bytes) {
        (None, None) => return Ok(None),
        (Some(pin), Some(body)) => (pin, body),
        _ => return Err(Closed::Partial),
    };
    let value: Prearchive = serde_json::from_slice(&body).map_err(|_| Closed::Partial)?;
    if value.operation.operation_id != op
        || value.operation.target != target
        || serde_json::to_vec(&value).map_err(|_| Closed::Partial)? != body
        || value.pin()?.sha256.as_slice() != pin
    {
        return Err(Closed::Conflict);
    }
    dir.sync_all().map_err(|e| io_closed(&e))?;
    Ok(Some(value))
}

impl SeedStore {
    pub(super) fn prearchive_exists(&self, op: Uuid, target: Origin) -> Result<bool, Closed> {
        let Some(dir) = self.window_directory(op, target, false)? else {
            return Ok(false);
        };
        Ok(read(&dir, op, target)?.is_some())
    }

    fn check_live_window(&self, value: &Prearchive) -> Result<(), Closed> {
        if let Some(pin) = value.live_window {
            let op = &value.operation;
            let saved = self.read_live(op.operation_id, op.target, pin)?;
            if !saved.first_generation_at(op.source.frozen_cut) {
                return Err(Closed::Conflict);
            }
        }
        Ok(())
    }

    pub fn pin_prearchive(&self, value: &Prearchive) -> Result<ReceiptRef, Closed> {
        let pin = value.pin()?;
        self.check_live_window(value)?;
        let op = value.operation.operation_id;
        let target = value.operation.target;
        let dir = self
            .window_directory(op, target, false)?
            .ok_or(Closed::Partial)?;
        if let Some(old) = read(&dir, op, target)? {
            return if &old == value {
                Ok(pin)
            } else {
                Err(Closed::Conflict)
            };
        }
        let bytes = serde_json::to_vec(value).map_err(|_| Closed::Envelope)?;
        let size = bytes.len() as u64;
        if size > LIMIT || self.used()?.saturating_add(size) > MAX_STORE_BYTES {
            return Err(Closed::Cap);
        }
        self.free_ok(size + 32)?;
        create(&dir, RESERVE, &pin.sha256)?;
        dir.sync_all().map_err(|e| io_closed(&e))?;
        create(&dir, TEMP, &bytes)?;
        self.free_ok(0)?;
        fs::linkat(&dir, TEMP, &dir, BODY, AtFlags::empty()).map_err(failure)?;
        fs::unlinkat(&dir, TEMP, AtFlags::empty()).map_err(failure)?;
        dir.sync_all().map_err(|e| io_closed(&e))?;
        if read(&dir, op, target)?.as_ref() != Some(value) {
            return Err(Closed::Partial);
        }
        Ok(pin)
    }

    pub fn read_prearchive(
        &self,
        op: Uuid,
        target: Origin,
        expected: ReceiptRef,
    ) -> Result<Prearchive, Closed> {
        let dir = self
            .window_directory(op, target, false)?
            .ok_or(Closed::Partial)?;
        let value = read(&dir, op, target)?.ok_or(Closed::Partial)?;
        if value.pin()? != expected {
            return Err(Closed::Conflict);
        }
        self.check_live_window(&value)?;
        Ok(value)
    }
}
