//! A byte-only adapter for the existing immutable native appearance selection.
//! Session and publication authority remains in the network composition.
use std::sync::Arc;
use yichen_contracts::{ServerPixelRoomAssetMetadata, TransferObjectRef};
use yichen_transfer::core::{CoreError, SourceSnapshot, TransferSource};

use crate::personal_pixel_room::NativePixelAiAppearance;
use crate::pixel_ai_appearance_cache::{AppearanceBlobSource, AppearanceCache};

pub(crate) struct NativePersonalAppearanceTransferSource {
    selection: Arc<NativePixelAiAppearance>,
    binding: yichen_contracts::PersonalAppearanceTransferBinding,
    object: TransferObjectRef,
}

impl NativePersonalAppearanceTransferSource {
    pub(crate) fn new(selection: Arc<NativePixelAiAppearance>,
        binding: yichen_contracts::PersonalAppearanceTransferBinding) -> Result<Self, CoreError> {
        binding.validate().map_err(|_| CoreError::InvalidContract)?;
        if selection.content_version != binding.content_version
            || selection.describe_personal_transfer_asset(&binding.asset.asset_id).map_err(map_error)? != binding.asset {
            return Err(CoreError::Conflict);
        }
        let object = binding.object().map_err(|_| CoreError::InvalidContract)?;
        Ok(Self { selection, binding, object })
    }
}

impl TransferSource for NativePersonalAppearanceTransferSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        if self.selection.content_version != self.binding.content_version
            || self.selection.describe_personal_transfer_asset(&self.binding.asset.asset_id).map_err(map_error)? != self.binding.asset {
            return Err(CoreError::Conflict);
        }
        Ok(SourceSnapshot { object: self.object.clone(), total_bytes: self.binding.asset.byte_length })
    }
    fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        self.describe()?;
        if object != &self.object { return Err(CoreError::Conflict); }
        let bytes = self.selection.read_transfer_asset(&self.binding.asset.asset_id, offset, length).map_err(map_error)?;
        self.describe()?;
        Ok(bytes)
    }
}

pub(crate) struct NativeAppearanceTransferSource {
    selection: Arc<NativePixelAiAppearance>,
    asset: ServerPixelRoomAssetMetadata,
    object: TransferObjectRef,
}

impl NativeAppearanceTransferSource {
    pub(crate) fn new(
        selection: Arc<NativePixelAiAppearance>,
        asset_id: &str,
        owner_member: &str,
        object: TransferObjectRef,
    ) -> Result<Self, CoreError> {
        object.validate().map_err(|_| CoreError::InvalidContract)?;
        let asset = selection
            .describe_transfer_asset(asset_id, owner_member)
            .map_err(map_error)?;
        if object.domain != "pixel.appearance" || object.version != asset.sha256 {
            return Err(CoreError::Conflict);
        }
        Ok(Self {
            selection,
            asset,
            object,
        })
    }
}

impl TransferSource for NativeAppearanceTransferSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        let current = self
            .selection
            .describe_transfer_asset(&self.asset.asset_id, &self.asset.owner_member_id)
            .map_err(map_error)?;
        if current != self.asset {
            return Err(CoreError::Conflict);
        }
        Ok(SourceSnapshot {
            object: self.object.clone(),
            total_bytes: self.asset.byte_length,
        })
    }

    fn read_chunk(
        &mut self,
        object: &TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        if object != &self.object {
            return Err(CoreError::Conflict);
        }
        self.selection
            .read_transfer_asset(&self.asset.asset_id, offset, length)
            .map_err(map_error)
    }
}

pub(crate) struct PublishedAppearanceBlobSource {
    cache: Arc<AppearanceCache>,
    workspace: String,
    member: String,
    version: String,
    source: AppearanceBlobSource,
}

impl PublishedAppearanceBlobSource {
    pub(crate) fn new(
        cache: Arc<AppearanceCache>,
        workspace: &str,
        member: &str,
        version: &str,
        asset: &ServerPixelRoomAssetMetadata,
        object: TransferObjectRef,
    ) -> Result<Self, CoreError> {
        let manifest = cache
            .manifest(workspace, member, version)
            .map_err(map_error)?;
        if manifest.asset(&asset.asset_id).map_err(map_error)? != asset {
            return Err(CoreError::Conflict);
        }
        let source = cache.transfer_blob_source(asset, object)?;
        let result = Self {
            cache,
            workspace: workspace.into(),
            member: member.into(),
            version: version.into(),
            source,
        };
        result.describe()?;
        Ok(result)
    }

    fn check_publication(&self) -> Result<(), CoreError> {
        let (current, _) = self
            .cache
            .active(&self.workspace, &self.member)
            .map_err(map_error)?
            .ok_or(CoreError::SourceUnavailable)?;
        if current != self.version {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}

impl TransferSource for PublishedAppearanceBlobSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        self.check_publication()?;
        self.source.describe()
    }

    fn read_chunk(
        &mut self,
        object: &TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.check_publication()?;
        let bytes = self.source.read_chunk(object, offset, length)?;
        self.check_publication()?;
        Ok(bytes)
    }
}

pub(super) fn map_error(error: &'static str) -> CoreError {
    match error {
        "remote.capability_arguments_invalid" | "pixel_room.ai_avatar_invalid" => {
            CoreError::InvalidContract
        }
        "pixel_room.appearance_version_conflict" => CoreError::Conflict,
        "pixel_room.storage_corrupt" | "pixel_room.appearance_integrity_failed" => {
            CoreError::Integrity
        }
        "remote.resource_not_found"
        | "pixel_room.asset_not_found"
        | "pixel_room.appearance_not_published" => CoreError::SourceUnavailable,
        "identity.authentication_required"
        | "identity.context_changed"
        | "pixel_room.source_owner_mismatch" => CoreError::Revoked,
        _ => CoreError::StorageUnavailable,
    }
}
