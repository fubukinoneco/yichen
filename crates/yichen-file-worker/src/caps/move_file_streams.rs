//! Consumption is the existing table's invalidate-before-convert boundary.
//! Neither a byte writer nor a publication-ready cap may survive conversion.
use super::*;
use yichen_file_native::{NativeMoveFilePublicationReady, NativeMoveFileStage};

pub(crate) struct ConsumedMoveStage {
    pub native: NativeMoveFileStage,
    pub parent: Option<Arc<Record>>,
}

pub(crate) struct ConsumedMoveReady {
    pub native: NativeMoveFilePublicationReady,
    pub parent: Option<Arc<Record>>,
}

impl Record {
    pub(crate) fn has_move_stage_origin_in(&self, private: &Arc<Record>) -> bool {
        self.has_private_stage_origin() && self._parent.as_ref().is_some_and(|origin| Arc::ptr_eq(origin, private))
    }
}

impl CapStore {
    fn consume_move_record(&self, cap: &Cap, original: Arc<Record>, kind: Kind)
        -> Result<Record, NativeError> {
        if !cap.validate(&self.generation, &self.source) || cap.kind != kind { return Err(NativeError::AccessDenied); }
        let removed = {
            let mut table = self.table.lock().map_err(|_| NativeError::Unavailable)?;
            let held = table.objects.get(&cap.id).ok_or(NativeError::Unavailable)?;
            if !Arc::ptr_eq(held, &original) || held.root != cap.root || held.kind != kind
                || held._parent.as_ref().is_none_or(|parent| parent.kind != Kind::PrivateDirectory) {
                return Err(NativeError::AccessDenied);
            }
            if Arc::strong_count(held) != 2 || Arc::weak_count(held) != 0 { return Err(NativeError::Conflict); }
            table.objects.remove(&cap.id).ok_or(NativeError::Unavailable)?
        };
        drop(removed);
        Arc::try_unwrap(original).map_err(|_| NativeError::EffectUncertain)
    }

    pub(crate) fn consume_move_stage(&self, cap: &Cap, original: Arc<Record>)
        -> Result<ConsumedMoveStage, NativeError> {
        let record = self.consume_move_record(cap, original, Kind::MoveFileStage)?;
        let Object::MoveFileStage(native) = record.object else { return Err(NativeError::EffectUncertain); };
        Ok(ConsumedMoveStage { native: native.into_inner().map_err(|_| NativeError::EffectUncertain)?, parent: record._parent })
    }

    pub(crate) fn consume_move_ready(&self, cap: &Cap, original: Arc<Record>)
        -> Result<ConsumedMoveReady, NativeError> {
        let record = self.consume_move_record(cap, original, Kind::MoveFilePublicationReady)?;
        let Object::MoveFilePublicationReady(native) = record.object else { return Err(NativeError::EffectUncertain); };
        Ok(ConsumedMoveReady { native: native.into_inner().map_err(|_| NativeError::EffectUncertain)?, parent: record._parent })
    }
}
