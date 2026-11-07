//! One Core-owned appearance cache, with current native ports rather than a
//! writer per view or source. Display retirement never cancels accepted bytes.
use std::sync::{Arc, Mutex, TryLockError, atomic::{AtomicU64, Ordering}};

use serde::Serialize;

use crate::{RemoteClient, SourceSelection, native_files::NativeFileConfig};

use super::{
    AppearanceCatalogue, CacheError, CacheLimits, NativeReceivedBodyStorage,
    PixelAppearanceView, PixelCacheActivity, PixelMediaSources, ReceivedCache,
    pixel_cache_activity,
};

struct Binding {
    storage_owner: String,
    catalogue: Arc<AppearanceCatalogue>,
    cache: Arc<ReceivedCache>,
    activity: Option<PixelCacheActivity>,
}

#[derive(Default)]
pub(crate) struct PixelCacheOwner {
    binding: Mutex<Option<Binding>>,
    generation: AtomicU64,
    pub(crate) sources: PixelMediaSources,
}

#[derive(Serialize)]
pub(crate) struct PixelViewOpen {
    pub view_id: String,
}

impl PixelCacheOwner {
    fn next_generation(&self) -> Result<u64, CacheError> {
        self.generation.fetch_update(Ordering::AcqRel, Ordering::Acquire, |generation| {
            generation.checked_add(1)
        }).map(|generation| generation + 1).map_err(|_| CacheError::Limited)
    }

    pub(crate) fn open_view(
        &self,
        client: &RemoteClient,
        selection: &SourceSelection,
        trusted_config: NativeFileConfig,
    ) -> Result<PixelViewOpen, CacheError> {
        let scope = client.selected_scope(selection).map_err(super::authority::local_error)?;
        let storage_owner = scope.material.identity.identity().person_id().as_str().to_owned();
        let mut binding = self.binding.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => CacheError::Busy,
            TryLockError::Poisoned(_) => CacheError::StorageUnavailable,
        })?;
        self.sources.retire_stale()?;
        let catalogue = match binding.as_ref().filter(|binding| binding.storage_owner == storage_owner) {
            Some(binding) => binding.catalogue.clone(),
            None => AppearanceCatalogue::new(&storage_owner)?,
        };
        // The authority and receiver admit their original work internally.
        let authority = Arc::new(client.native_appearance_authority(
            selection, catalogue.clone(), self.next_generation()?,
        )?);
        let activity = pixel_cache_activity(&authority)?;
        let receiver = NativeReceivedBodyStorage::from_authority(&authority, trusted_config)?;
        let cache = match binding.as_mut() {
            Some(binding) if binding.storage_owner == storage_owner
                && binding.activity.as_ref() == Some(&activity) => binding.cache.clone(),
            Some(binding) => {
                // The native port is source-bound. Do not create a second writer
                // or silently retire a different source's still-legal views.
                if self.sources.has_views()? { return Err(CacheError::Busy); }
                if binding.storage_owner == storage_owner {
                    binding.cache.controlled_reopen(receiver.clone(), CacheLimits::default())?
                } else {
                    binding.cache.retire_for_owner_change()?;
                    binding.activity = None;
                    ReceivedCache::open(receiver.clone(), CacheLimits::default())?
                }
            }
            None => ReceivedCache::open(receiver.clone(), CacheLimits::default())?,
        };
        // Retain the actual new RAM owner even if source retirement races the
        // final publication check; the previous cache may already be Replaced.
        *binding = Some(Binding {
            storage_owner, catalogue, cache: cache.clone(), activity: Some(activity.clone()),
        });
        let view = PixelAppearanceView::new(authority.clone(), cache, receiver)?;
        let view_id = self.sources.attach(view)?;
        match pixel_cache_activity(&authority) {
            Ok(current) if current == activity => {}
            result => {
                let _ = self.sources.close(selection, &view_id);
                return Err(result.err().unwrap_or(CacheError::ContextChanged));
            }
        }
        Ok(PixelViewOpen { view_id })
    }
}

impl RemoteClient {
    pub(crate) fn pixel_appearance_open_view(
        &self,
        selection: &SourceSelection,
        trusted_config: NativeFileConfig,
    ) -> Result<PixelViewOpen, CacheError> {
        self.core.pixel_cache.open_view(self, selection, trusted_config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_generations_are_nonzero_and_overflow_does_not_revive_an_old_view() {
        let owner = PixelCacheOwner::default();
        assert_eq!(owner.next_generation(), Ok(1));
        assert_eq!(owner.next_generation(), Ok(2));
        owner.generation.store(u64::MAX, Ordering::Release);
        assert_eq!(owner.next_generation(), Err(CacheError::Limited));
        assert_eq!(owner.generation.load(Ordering::Acquire), u64::MAX);
    }
}
