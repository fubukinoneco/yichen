//! Personal source-aware projection in the original appearance cache, stages,
//! chunks and receipts. No Server member, queue or task state is synthesized.
use super::*;
use std::sync::Arc;
use yichen_contracts::{AuthenticatedTransferContext, PdiHostSourceRefV1, PdiSoftwareSourceRefV1,
    PersonalAppearanceTransferAsset, PersonalAppearanceTransferBinding, TransferCommitReceipt,
    TransferCommitStatus, TransferObjectRef, UnifiedTransferDescriptor};
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError,
    SourceSnapshot, TransferSink, TransferSource};

#[path = "appearance_personal_receiver.rs"]
mod receiver;
pub(crate) use receiver::PersonalAppearanceReceiverIntake;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonalAppearanceManifest {
    pub source_ref: PdiSoftwareSourceRefV1,
    pub content_version: String,
    pub character: Value,
    pub assets: Vec<PersonalAppearanceTransferAsset>,
}

impl PersonalAppearanceManifest {
    pub(crate) fn describe(&self,uploaded:u64)->Result<Value,&'static str>{
        Ok(json!({"source_ref":self.source_ref,"content_version":self.content_version,"selection_revision":self.content_version,
            "total_byte_length":self.content_encoded()?.len(),"unique_uploaded_asset_bytes":uploaded}))
    }
    pub(crate) fn read_fragment(&self,offset:usize,max:usize,known:Option<&str>)->Result<Value,&'static str>{
        let encoded=self.content_encoded()?;
        if max==0||max>PART_BYTES||offset>encoded.len()||!encoded.is_char_boundary(offset){return Err("workspace.invalid_request");}
        let mut end=offset.saturating_add(max).min(encoded.len());while !encoded.is_char_boundary(end){end-=1;}
        if end==offset&&offset<encoded.len(){return Err("workspace.invalid_request");}
        let cached=known==Some(self.content_version.as_str());
        Ok(json!({"source_ref":self.source_ref,"content_version":self.content_version,"selection_revision":self.content_version,
            "total_byte_length":encoded.len(),"byte_offset":offset,"next_byte_offset":end,"eof":end==encoded.len(),"cached":cached,
            "fragment":if cached {""}else{&encoded[offset..end]}}))
    }
    pub(crate) fn content_encoded(&self) -> Result<String, &'static str> {
        serde_json::to_string(&json!({"character":self.character,"assets":self.assets})).map_err(json_error)
    }
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        self.source_ref.validate().map_err(|_| "pixel_room.appearance_invalid")?;
        if self.character["ownerId"] != self.source_ref.person_id
            || yichen_server::compute_personal_pixel_ai_appearance_version(&self.character, &self.assets)
            .map_err(|_| "pixel_room.appearance_invalid")? != self.content_version
            || serde_json::to_vec(self).map_err(json_error)?.len() > MANIFEST_MAX_BYTES {
            return Err("pixel_room.appearance_invalid");
        }
        Ok(())
    }
}

fn keys(host: &PdiHostSourceRefV1, source: &PdiSoftwareSourceRefV1) -> Result<(String, String), &'static str> {
    let namespace = PersonalAppearanceTransferBinding::source_namespace(host, source)
        .map_err(|_| "pixel_room.source_owner_mismatch")?;
    let host = digest(&serde_json::to_vec(&("personal-appearance-cache-host.v1", host)).map_err(json_error)?);
    Ok((format!("personal:{host}"), namespace))
}

impl AppearanceCache {
    /// Verified bytes only; the native caller still proves current source
    /// visibility. A cached declaration never grants remote read authority.
    pub(crate) fn personal_verified_blob(&self,binding:&PersonalAppearanceTransferBinding)->Result<Vec<u8>,&'static str>{
        binding.validate().map_err(|_|"pixel_room.appearance_invalid")?;
        let connection=self.open()?;
        let manifest=personal_manifest_in(&connection,&binding.host_source_ref,&binding.source_ref,&binding.content_version)?;
        if !manifest.assets.contains(&binding.asset){return Err("pixel_room.source_owner_mismatch");}
        let bytes=connection.query_row("SELECT bytes FROM blobs WHERE digest=?1",[&binding.asset.sha256],|row|row.get::<_,Vec<u8>>(0))
            .optional().map_err(storage)?.ok_or("pixel_room.appearance_upload_incomplete")?;
        verify_blob_content(&binding.asset.sha256,binding.asset.byte_length,&bytes)?;Ok(bytes)
    }
    pub(crate) fn personal_blob_range(&self,binding:&PersonalAppearanceTransferBinding,offset:u64,max:u32)->Result<Value,&'static str>{
        binding.validate().map_err(|_|"pixel_room.appearance_invalid")?;
        if offset>binding.asset.byte_length||max==0||max as usize>PART_BYTES{return Err("remote.capability_arguments_invalid");}
        let connection=self.open()?;
        let manifest=personal_manifest_in(&connection,&binding.host_source_ref,&binding.source_ref,&binding.content_version)?;
        if !manifest.assets.contains(&binding.asset){return Err("pixel_room.source_owner_mismatch");}
        let length=(binding.asset.byte_length-offset).min(u64::from(max));
        let bytes:Vec<u8>=connection.query_row("SELECT substr(bytes,?2,?3) FROM blobs WHERE digest=?1 AND length(bytes)=?4",
            params![binding.asset.sha256,offset+1,length,binding.asset.byte_length],|row|row.get(0)).optional().map_err(storage)?
            .ok_or("pixel_room.appearance_upload_incomplete")?;
        if bytes.len()!=length as usize{return Err("pixel_room.appearance_integrity_failed");}
        Ok(json!({"asset_id":binding.asset.asset_id,"byte_offset":offset,"next_byte_offset":offset+length,"eof":offset+length==binding.asset.byte_length,
            "bytes_base64":Base64UrlUnpadded::encode_string(&bytes)}))
    }
    pub(crate) fn personal_missing_assets(&self,host:&PdiHostSourceRefV1,source:&PdiSoftwareSourceRefV1,version:&str)
        ->Result<Vec<String>,&'static str>{
        let connection=self.open()?;let manifest=personal_manifest_in(&connection,host,source,version)?;
        let mut missing=Vec::new();
        for asset in &manifest.assets{
            let bytes:Option<Vec<u8>>=connection.query_row("SELECT bytes FROM blobs WHERE digest=?1",[&asset.sha256],|row|row.get(0))
                .optional().map_err(storage)?;
            if bytes.as_ref().is_none_or(|bytes|verify_blob_content(&asset.sha256,asset.byte_length,bytes).is_err()){
                missing.push(asset.asset_id.clone());
            }
        }Ok(missing)
    }
    pub(crate) fn with_personal_active_version<T>(&self,host:&PdiHostSourceRefV1,source:&PdiSoftwareSourceRefV1,
        version:&str,effect:impl FnOnce()->Result<T,CoreError>)->Result<T,CoreError>{
        let (scope,key)=keys(host,source).map_err(map_error)?;
        let mut connection=self.open().map_err(map_error)?;
        let tx=connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_|CoreError::StorageUnavailable)?;
        let active:Option<String>=tx.query_row("SELECT version FROM active WHERE scope=?1 AND member=?2",params![scope,key],|row|row.get(0))
            .optional().map_err(|_|CoreError::StorageUnavailable)?;
        if active.as_deref()!=Some(version){return Err(CoreError::Conflict);}
        let result=effect()?;
        tx.commit().map_err(|_|CoreError::EffectUncertain)?;Ok(result)
    }

    pub(crate) fn put_personal_builtin_blob(&self,asset:&PersonalAppearanceTransferAsset,bytes:&[u8])->Result<(),&'static str>{
        asset.validate().map_err(|_|"pixel_room.appearance_invalid")?;
        verify_blob_content(&asset.sha256,asset.byte_length,bytes)?;
        let mut connection=self.open()?;
        let tx=connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(storage)?;
        insert_blob_content(&tx,&asset.sha256,asset.byte_length,bytes)?;tx.commit().map_err(storage)
    }
    pub(crate) fn publish_personal_manifest_part(&self, host: &PdiHostSourceRefV1,
        source: &PdiSoftwareSourceRefV1, payload: &Value) -> Result<Value, &'static str> {
        let request: ManifestPart = serde_json::from_value(payload.clone()).map_err(json_error)?;
        let (scope, key) = keys(host, source)?;
        let mut connection = self.open()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(storage)?;
        let mut missing = Vec::new();
        let document = store_manifest_parts(&tx, &scope, &key, &request)?;
        let complete = document.is_some();
        if let Some(document) = document {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Content { character: Value, assets: Vec<PersonalAppearanceTransferAsset> }
            let content: Content = serde_json::from_str(&document).map_err(json_error)?;
            let manifest = PersonalAppearanceManifest { source_ref: source.clone(), content_version: request.content_version.clone(),
                character: content.character, assets: content.assets };
            manifest.validate()?;
            if manifest.character["ownerId"] != source.person_id { return Err("pixel_room.source_owner_mismatch"); }
            let encoded = serde_json::to_string(&manifest).map_err(json_error)?;
            let previous: Option<String> = tx.query_row("SELECT document FROM manifests WHERE scope=?1 AND member=?2 AND version=?3",
                params![scope,key,request.content_version], |row| row.get(0)).optional().map_err(storage)?;
            if previous.as_ref().is_some_and(|previous| previous != &encoded) { return Err("pixel_room.appearance_version_conflict"); }
            tx.execute("INSERT INTO manifests(scope,member,version,person,device,document) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT DO NOTHING",
                params![scope,key,request.content_version,source.person_id,source.device_id,encoded]).map_err(storage)?;
            for asset in &manifest.assets {
                let bytes: Option<Vec<u8>> = tx.query_row("SELECT bytes FROM blobs WHERE digest=?1", [&asset.sha256],
                    |row| row.get(0)).optional().map_err(storage)?;
                if bytes.as_ref().is_none_or(|bytes| verify_blob_content(&asset.sha256, asset.byte_length, bytes).is_err()) {
                    missing.push(asset.asset_id.clone());
                }
            }
        }
        tx.commit().map_err(storage)?;
        Ok(json!({"source_ref":source,"content_version":request.content_version,"complete":complete,"missing_asset_ids":missing}))
    }

    pub(crate) fn commit_personal_manifest(&self, host: &PdiHostSourceRefV1, source: &PdiSoftwareSourceRefV1,
        version: &str, expected_version: Option<&str>) -> Result<Value, &'static str> {
        hex_id(version, 64)?;
        if let Some(expected) = expected_version { hex_id(expected, 64)?; }
        let (scope, key) = keys(host, source)?;
        let mut connection = self.open()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(storage)?;
        let manifest = personal_manifest_in(&tx, host, source, version)?;
        let active: Option<String> = tx.query_row("SELECT version FROM active WHERE scope=?1 AND member=?2",
            params![scope,key], |row| row.get(0)).optional().map_err(storage)?;
        if active.as_deref() != expected_version && active.as_deref() != Some(version) {
            return Err("pixel_room.appearance_version_conflict");
        }
        for asset in &manifest.assets {
            let bytes: Option<Vec<u8>> = tx.query_row("SELECT bytes FROM blobs WHERE digest=?1", [&asset.sha256],
                |row| row.get(0)).optional().map_err(storage)?;
            verify_blob_content(&asset.sha256, asset.byte_length, &bytes.ok_or("pixel_room.appearance_upload_incomplete")?)?;
        }
        tx.execute("INSERT INTO active(scope,member,version,device) VALUES(?1,?2,?3,?4) ON CONFLICT(scope,member)
            DO UPDATE SET version=excluded.version,device=excluded.device",params![scope,key,version,source.device_id]).map_err(storage)?;
        tx.execute("DELETE FROM manifest_parts WHERE scope=?1 AND member=?2", params![scope,key]).map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok(json!({"source_ref":source,"content_version":version,"selection_revision":version,"committed":true}))
    }
    pub(crate) fn install_personal_manifest(&self, host: &PdiHostSourceRefV1,
        manifest: &PersonalAppearanceManifest, activate: bool) -> Result<(), &'static str> {
        manifest.validate()?;
        let (scope, source) = keys(host, &manifest.source_ref)?;
        let document = serde_json::to_string(manifest).map_err(json_error)?;
        let mut connection = self.open()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(storage)?;
        let previous: Option<String> = tx.query_row(
            "SELECT document FROM manifests WHERE scope=?1 AND member=?2 AND version=?3",
            params![scope,source,manifest.content_version], |row| row.get(0)).optional().map_err(storage)?;
        if previous.as_ref().is_some_and(|previous| previous != &document) {
            return Err("pixel_room.appearance_version_conflict");
        }
        tx.execute("INSERT INTO manifests(scope,member,version,person,device,document) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT DO NOTHING",
            params![scope,source,manifest.content_version,manifest.source_ref.person_id,
                manifest.source_ref.device_id,document]).map_err(storage)?;
        if activate {
            for asset in &manifest.assets {
                let bytes: Option<Vec<u8>> = tx.query_row("SELECT bytes FROM blobs WHERE digest=?1",
                    [&asset.sha256], |row| row.get(0)).optional().map_err(storage)?;
                verify_blob_content(&asset.sha256, asset.byte_length,
                    &bytes.ok_or("pixel_room.appearance_integrity_failed")?)?;
            }
            tx.execute("INSERT INTO active(scope,member,version,device) VALUES(?1,?2,?3,?4)
                ON CONFLICT(scope,member) DO UPDATE SET version=excluded.version,device=excluded.device",
                params![scope,source,manifest.content_version,manifest.source_ref.device_id]).map_err(storage)?;
        }
        tx.commit().map_err(storage)
    }

    pub(crate) fn personal_manifest(&self, host: &PdiHostSourceRefV1, source: &PdiSoftwareSourceRefV1,
        version: &str) -> Result<PersonalAppearanceManifest, &'static str> {
        let connection = self.open()?;
        personal_manifest_in(&connection, host, source, version)
    }

    pub(crate) fn active_personal_manifest(&self, host: &PdiHostSourceRefV1, source: &PdiSoftwareSourceRefV1)
        -> Result<Option<PersonalAppearanceManifest>, &'static str> {
        let (scope, key) = keys(host, source)?;
        let connection = self.open()?;
        let version: Option<String> = connection.query_row("SELECT version FROM active WHERE scope=?1 AND member=?2",
            params![scope,key], |row| row.get(0)).optional().map_err(storage)?;
        version.map(|version| personal_manifest_in(&connection, host, source, &version)).transpose()
    }

    pub(crate) fn personal_blob_source(self: &Arc<Self>, binding: &PersonalAppearanceTransferBinding)
        -> Result<Box<dyn TransferSource + Send>, CoreError> {
        binding.validate().map_err(|_| CoreError::InvalidContract)?;
        let source = PersonalBlobSource { cache: self.clone(), binding: binding.clone() };
        source.describe()?;
        Ok(Box::new(source))
    }

    pub(crate) fn register_personal_source_checkpoint(&self, descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext, request_sha256: &str, binding: &PersonalAppearanceTransferBinding,
        source: &dyn TransferSource, guard: &dyn AuthorizationGuard, now: u64) -> Result<(), CoreError> {
        binding.validate_task(descriptor, &context.actor).map_err(|_| CoreError::InvalidContract)?;
        if descriptor.direction != yichen_contracts::TransferDirection::Download
            || source.describe()? != (SourceSnapshot { object: descriptor.source.clone(), total_bytes: descriptor.total_bytes }) {
            return Err(CoreError::Conflict);
        }
        guard.authorize(context, descriptor, AuthorizationPoint::Enqueue)?;
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::StorageUnavailable)?;
        tx.execute("INSERT INTO unified_asset_source_checkpoints(source_id,operation_id,transfer_id,descriptor_json,
            actor_json,request_sha256,binding_json,created_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT DO NOTHING",
            params![context.source_id,descriptor.identity.idempotency_key,descriptor.identity.transfer_id,encode(descriptor)?,
                encode(&context.actor)?,request_sha256,encode(binding)?,now]).map_err(|_| CoreError::Conflict)?;
        check_source_checkpoint(&tx, descriptor, context, request_sha256, binding)?;
        tx.commit().map_err(|_| CoreError::EffectUncertain)
    }

    pub(crate) fn check_personal_source_checkpoint(&self, descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext, request_sha256: &str, binding: &PersonalAppearanceTransferBinding)
        -> Result<(), CoreError> {
        check_source_checkpoint(&self.open().map_err(map_error)?, descriptor, context, request_sha256, binding)
    }

    pub(crate) fn prepare_personal_asset_sink<'a>(self: &Arc<Self>, binding: &PersonalAppearanceTransferBinding,
        descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext, request_sha256: &str,
        native_device: &str, storage_owner: &str, guard: Arc<dyn AuthorizationGuard + Send + Sync+'a>,
        fence: Arc<dyn AppearanceCommitFence+'a>, now: u64, preparation_point: AuthorizationPoint) -> Result<PersonalAppearanceSink<'a>, CoreError> {
        binding.validate_task(descriptor, &context.actor).map_err(|_| CoreError::InvalidContract)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        yichen_contracts::validate_transfer_sha256(request_sha256).map_err(|_| CoreError::InvalidContract)?;
        if context.source_id != descriptor.identity.source_id || native_device.is_empty()
            || storage_owner.is_empty() || now == 0 { return Err(CoreError::Conflict); }
        if !matches!(preparation_point,AuthorizationPoint::Enqueue|AuthorizationPoint::Resume){return Err(CoreError::InvalidState);}
        guard.authorize(context, descriptor, preparation_point)?;
        let staging_id = format!("personal-{}", digest(&serde_json::to_vec(&(
            "personal-appearance-stage.v1", &descriptor.identity, &context.actor,
            binding, native_device, storage_owner, request_sha256,
        )).map_err(|_| CoreError::InvalidContract)?));
        let mut connection = self.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::StorageUnavailable)?;
        let manifest = personal_manifest_in(&tx, &binding.host_source_ref, &binding.source_ref, &binding.content_version).map_err(map_error)?;
        if !manifest.assets.contains(&binding.asset) { return Err(CoreError::Conflict); }
        let previous: Option<String> = tx.query_row(
            "SELECT staging_id FROM unified_asset_staging WHERE scope=?1 AND upload_operation_id=?2",
            params![context.source_id,descriptor.identity.idempotency_key], |row| row.get(0))
            .optional().map_err(|_| CoreError::StorageUnavailable)?;
        if previous.as_ref().is_some_and(|previous| previous != &staging_id) { return Err(CoreError::Conflict); }
        if previous.is_none() {
            let count: u32 = tx.query_row("SELECT count(*) FROM unified_asset_staging WHERE retired_ms IS NULL", [], |row| row.get(0))
                .map_err(|_| CoreError::StorageUnavailable)?;
            if count >= 128 { return Err(CoreError::LimitExceeded); }
            tx.execute("INSERT INTO unified_asset_staging(staging_id,scope,member,version,asset_json,native_device,
                storage_owner,object_json,descriptor_json,context_json,created_ms,upload_operation_id,upload_intent_json)
                VALUES(?1,?2,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![staging_id,context.source_id,binding.content_version,encode(binding)?,native_device,storage_owner,
                    encode(&descriptor.sink)?,encode(descriptor)?,encode(context)?,now,
                    descriptor.identity.idempotency_key,request_sha256]).map_err(|_| CoreError::Conflict)?;
        } else {
            let (old_descriptor, old_context, old_binding, digest, retired): (String,String,String,String,Option<u64>) = tx.query_row(
                "SELECT descriptor_json,context_json,asset_json,upload_intent_json,retired_ms FROM unified_asset_staging WHERE staging_id=?1",
                [&staging_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))
                .map_err(|_| CoreError::StorageUnavailable)?;
            let old_context: AuthenticatedTransferContext = decode(&old_context)?;
            if retired.is_some() || decode::<UnifiedTransferDescriptor>(&old_descriptor)? != *descriptor
                || decode::<PersonalAppearanceTransferBinding>(&old_binding)? != *binding || digest != request_sha256
                || old_context.actor != context.actor || old_context.source_id != context.source_id {
                return Err(CoreError::Conflict);
            }
            tx.execute("UPDATE unified_asset_staging SET context_json=?2 WHERE staging_id=?1",
                params![staging_id,encode(context)?]).map_err(|_| CoreError::StorageUnavailable)?;
        }
        tx.commit().map_err(|_| CoreError::EffectUncertain)?;
        Ok(PersonalAppearanceSink { cache: self.clone(), staging_id, binding: binding.clone(),
            descriptor: descriptor.clone(), context: context.clone(), native_device: native_device.into(),
            storage_owner: storage_owner.into(), guard, fence })
    }
}

fn check_source_checkpoint(connection: &Connection, descriptor: &UnifiedTransferDescriptor,
    context: &AuthenticatedTransferContext, request_sha256: &str, binding: &PersonalAppearanceTransferBinding)
    -> Result<(), CoreError> {
    let (original, actor, digest, source): (String,String,String,String) = connection.query_row(
        "SELECT descriptor_json,actor_json,request_sha256,binding_json FROM unified_asset_source_checkpoints
         WHERE source_id=?1 AND operation_id=?2 AND transfer_id=?3",
        params![context.source_id,descriptor.identity.idempotency_key,descriptor.identity.transfer_id],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).map_err(|_| CoreError::Conflict)?;
    if decode::<UnifiedTransferDescriptor>(&original)? != *descriptor
        || decode::<yichen_contracts::TransferActor>(&actor)? != context.actor || digest != request_sha256
        || decode::<PersonalAppearanceTransferBinding>(&source)? != *binding { return Err(CoreError::Conflict); }
    Ok(())
}

fn personal_manifest_in(connection: &Connection, host: &PdiHostSourceRefV1, source: &PdiSoftwareSourceRefV1,
    version: &str) -> Result<PersonalAppearanceManifest, &'static str> {
    let (scope, key) = keys(host, source)?;
    let document: String = connection.query_row("SELECT document FROM manifests WHERE scope=?1 AND member=?2 AND version=?3",
        params![scope,key,version], |row| row.get(0)).optional().map_err(storage)?
        .ok_or("pixel_room.appearance_not_published")?;
    let manifest: PersonalAppearanceManifest = serde_json::from_str(&document).map_err(json_error)?;
    manifest.validate()?;
    if &manifest.source_ref != source || manifest.content_version != version { return Err("pixel_room.appearance_version_conflict"); }
    Ok(manifest)
}

struct PersonalBlobSource { cache: Arc<AppearanceCache>, binding: PersonalAppearanceTransferBinding }
impl TransferSource for PersonalBlobSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        let manifest = self.cache.active_personal_manifest(&self.binding.host_source_ref, &self.binding.source_ref)
            .map_err(map_error)?.ok_or(CoreError::SourceUnavailable)?;
        if manifest.content_version != self.binding.content_version || !manifest.assets.contains(&self.binding.asset) {
            return Err(CoreError::Conflict);
        }
        Ok(SourceSnapshot { object: self.binding.object().map_err(|_| CoreError::InvalidContract)?, total_bytes: self.binding.asset.byte_length })
    }
    fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        if &self.describe()?.object != object || length == 0 || length > yichen_contracts::TRANSFER_CHUNK_BYTES
            || offset.checked_add(u64::from(length)).is_none_or(|end| end > self.binding.asset.byte_length) {
            return Err(CoreError::Conflict);
        }
        let bytes: Vec<u8> = self.cache.open().map_err(map_error)?.query_row(
            "SELECT substr(bytes,?2,?3) FROM blobs WHERE digest=?1 AND length(bytes)=?4",
            params![self.binding.asset.sha256,offset+1,length,self.binding.asset.byte_length], |row| row.get(0))
            .map_err(|_| CoreError::SourceUnavailable)?;
        if bytes.len() != length as usize { return Err(CoreError::Integrity); }
        self.describe()?;
        Ok(bytes)
    }
}

pub(crate) struct PersonalAppearanceSink<'a> {
    cache: Arc<AppearanceCache>,
    pub(crate) staging_id: String,
    binding: PersonalAppearanceTransferBinding,
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
    native_device: String,
    storage_owner: String,
    guard: Arc<dyn AuthorizationGuard + Send + Sync+'a>,
    fence: Arc<dyn AppearanceCommitFence+'a>,
}

impl PersonalAppearanceSink<'_> {
    fn check_row(&self, connection: &Connection) -> Result<(), CoreError> {
        let row: Option<(String,String,String,String,String,String,Option<u64>)> = connection.query_row(
            "SELECT asset_json,descriptor_json,context_json,object_json,native_device,storage_owner,retired_ms
             FROM unified_asset_staging WHERE staging_id=?1", [&self.staging_id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?)))
            .optional().map_err(|_| CoreError::StorageUnavailable)?;
        let Some((binding,descriptor,context,object,device,owner,retired)) = row else { return Err(CoreError::Conflict); };
        if retired.is_some() || decode::<PersonalAppearanceTransferBinding>(&binding)? != self.binding
            || decode::<UnifiedTransferDescriptor>(&descriptor)? != self.descriptor
            || decode::<AuthenticatedTransferContext>(&context)? != self.context
            || decode::<TransferObjectRef>(&object)? != self.descriptor.sink
            || device != self.native_device || owner != self.storage_owner { return Err(CoreError::Conflict); }
        let manifest = personal_manifest_in(connection, &self.binding.host_source_ref,
            &self.binding.source_ref, &self.binding.content_version).map_err(map_error)?;
        if !manifest.assets.contains(&self.binding.asset) { return Err(CoreError::Conflict); }
        Ok(())
    }

    fn check(&self, descriptor: &UnifiedTransferDescriptor, staging: &str, point: AuthorizationPoint)
        -> Result<(), CoreError> {
        if descriptor != &self.descriptor || staging != self.staging_id { return Err(CoreError::Conflict); }
        self.guard.authorize(&self.context, descriptor, point)?;
        self.check_row(&self.cache.open().map_err(map_error)?)
    }

    fn read(&self, descriptor: &UnifiedTransferDescriptor, staging: &str, offset: u64, length: u32,
        point: AuthorizationPoint) -> Result<Vec<u8>, CoreError> {
        self.check(descriptor, staging, point)?;
        if descriptor.chunk_length(offset).ok() != Some(length) { return Err(CoreError::Conflict); }
        let bytes: Vec<u8> = self.cache.open().map_err(map_error)?.query_row(
            "SELECT bytes FROM unified_asset_chunks WHERE staging_id=?1 AND offset=?2",
            params![staging,offset], |row| row.get(0)).map_err(|_| CoreError::StorageUnavailable)?;
        if bytes.len() != length as usize { return Err(CoreError::Integrity); }
        self.guard.authorize(&self.context, descriptor, point)?;
        Ok(bytes)
    }
}

impl TransferSink for PersonalAppearanceSink<'_> {
    fn expected_storage_owner(&self, descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext)
        -> Result<String, CoreError> {
        if descriptor != &self.descriptor || context.actor != self.context.actor
            || context.source_id != self.context.source_id { return Err(CoreError::Conflict); }
        self.guard.authorize(context, descriptor, AuthorizationPoint::RecoverReceipt)?;
        Ok(self.storage_owner.clone())
    }
    fn write_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str, offset: u64, bytes: &[u8])
        -> Result<(), CoreError> {
        self.check(descriptor, staging, AuthorizationPoint::WriteStaging)?;
        let length = descriptor.chunk_length(offset).map_err(|_| CoreError::InvalidContract)?;
        if bytes.len() != length as usize { return Err(CoreError::Integrity); }
        let mut connection = self.cache.open().map_err(map_error)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::StorageUnavailable)?;
        self.check_row(&tx)?;
        let previous: Option<Vec<u8>> = tx.query_row("SELECT bytes FROM unified_asset_chunks WHERE staging_id=?1 AND offset=?2",
            params![staging,offset], |row| row.get(0)).optional().map_err(|_| CoreError::StorageUnavailable)?;
        if let Some(previous) = previous {
            if previous != bytes { return Err(CoreError::Conflict); }
        } else {
            let used: u64 = tx.query_row("SELECT (SELECT coalesce(sum(length(bytes)),0) FROM blobs)+
                (SELECT coalesce(sum(length(bytes)),0) FROM unified_asset_chunks)+
                (SELECT coalesce(sum(length(bytes)),0) FROM blob_parts)", [], |row| row.get(0))
                .map_err(|_| CoreError::StorageUnavailable)?;
            if used.checked_add(bytes.len() as u64).is_none_or(|used| used > CACHE_MAX_BYTES) { return Err(CoreError::LimitExceeded); }
            tx.execute("INSERT INTO unified_asset_chunks(staging_id,offset,length,sha256,bytes) VALUES(?1,?2,?3,?4,?5)",
                params![staging,offset,length,digest(bytes),bytes]).map_err(|_| CoreError::StorageUnavailable)?;
            if descriptor.direction==yichen_contracts::TransferDirection::Upload{
                tx.execute("INSERT INTO transfers(scope,member,version,uploaded_bytes) VALUES(?1,?1,?2,?3)
                    ON CONFLICT(scope,member,version) DO UPDATE SET uploaded_bytes=uploaded_bytes+excluded.uploaded_bytes",
                    params![self.context.source_id,self.binding.content_version,bytes.len() as u64]).map_err(|_|CoreError::StorageUnavailable)?;
            }
        }
        tx.commit().map_err(|_| CoreError::StorageUnavailable)?;
        self.guard.authorize(&self.context, descriptor, AuthorizationPoint::WriteStaging)
    }
    fn read_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str, offset: u64, length: u32)
        -> Result<Vec<u8>, CoreError> { self.read(descriptor, staging, offset, length, AuthorizationPoint::Verify) }
    fn read_resume_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str, offset: u64, length: u32)
        -> Result<Vec<u8>, CoreError> { self.read(descriptor, staging, offset, length, AuthorizationPoint::Resume) }
    fn qualify_resume(&self, descriptor: &UnifiedTransferDescriptor, staging: &str, context: &AuthenticatedTransferContext)
        -> Result<(), CoreError> {
        if context != &self.context { return Err(CoreError::Conflict); }
        self.check(descriptor, staging, AuthorizationPoint::Resume)
    }
    fn qualify_current_write(&self, descriptor: &UnifiedTransferDescriptor, staging: &str, context: &AuthenticatedTransferContext)
        -> Result<(), CoreError> {
        if context != &self.context { return Err(CoreError::Conflict); }
        self.check(descriptor, staging, AuthorizationPoint::WriteStaging)
    }
    fn commit(&mut self, request: CommitRequest<'_>, context: &AuthenticatedTransferContext, guard: &dyn AuthorizationGuard)
        -> Result<TransferCommitReceipt, CoreError> {
        self.check(request.descriptor, request.staging_id, AuthorizationPoint::Commit)?;
        if context != &self.context || request.sha256 != self.binding.asset.sha256 { return Err(CoreError::Conflict); }
        guard.authorize(context, request.descriptor, AuthorizationPoint::Commit)?;
        let mut called = false;
        self.fence.with_commit(context, request.descriptor, &mut || {
            if std::mem::replace(&mut called, true) { return Err(CoreError::InvalidState); }
            let mut connection = self.cache.open().map_err(map_error)?;
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| CoreError::StorageUnavailable)?;
            self.check_row(&tx)?;
            if request.descriptor.direction==yichen_contracts::TransferDirection::Download {
                receiver::require_accepted_receiver(&tx,self)?;
            }
            let mut bytes = Vec::with_capacity(self.binding.asset.byte_length as usize);
            {
                let mut statement = tx.prepare("SELECT offset,bytes,authenticated_sha256 FROM unified_asset_chunks WHERE staging_id=?1 ORDER BY offset")
                    .map_err(|_| CoreError::StorageUnavailable)?;
                let rows = statement.query_map([request.staging_id], |row| Ok((row.get::<_,u64>(0)?,row.get::<_,Vec<u8>>(1)?,row.get::<_,Option<String>>(2)?)))
                    .map_err(|_| CoreError::StorageUnavailable)?;
                for row in rows {
                    let (offset, chunk, authenticated) = row.map_err(|_| CoreError::StorageUnavailable)?;
                    if offset != bytes.len() as u64 || bytes.len()+chunk.len() > self.binding.asset.byte_length as usize
                        || request.descriptor.chunk_length(offset).ok() != Some(chunk.len() as u32) { return Err(CoreError::Integrity); }
                    if request.descriptor.direction==yichen_contracts::TransferDirection::Download
                        &&authenticated.as_deref()!=Some(digest(&chunk).as_str()){return Err(CoreError::Integrity);}
                    bytes.extend(chunk);
                }
            }
            verify_blob_content(&self.binding.asset.sha256, self.binding.asset.byte_length, &bytes).map_err(map_error)?;
            let receipt = TransferCommitReceipt { identity: request.descriptor.identity.clone(), status: TransferCommitStatus::Committed,
                object: request.descriptor.sink.clone(), storage_owner: self.storage_owner.clone(), actor: context.actor.clone(),
                size_bytes: bytes.len() as u64, sha256: request.sha256.into(), receipt_id: format!("appearance-{}",self.staging_id) };
            receipt.validate().map_err(|_| CoreError::ReceiptMismatch)?;
            insert_blob_content(&tx, &self.binding.asset.sha256, self.binding.asset.byte_length, &bytes).map_err(map_error)?;
            tx.execute("INSERT INTO unified_asset_receipts VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![receipt.identity.source_id,receipt.identity.transfer_id,receipt.identity.idempotency_key,
                    encode(request.descriptor)?,encode(&context.actor)?,receipt.storage_owner,encode(&receipt)?])
                .map_err(|_| CoreError::Conflict)?;
            tx.execute("DELETE FROM unified_asset_staging WHERE staging_id=?1",[request.staging_id]).map_err(|_| CoreError::StorageUnavailable)?;
            tx.commit().map_err(|_| CoreError::EffectUncertain)?;
            Ok(receipt)
        })
    }
    fn lookup_receipt(&mut self, descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext)
        -> Result<Option<TransferCommitReceipt>, CoreError> {
        self.expected_storage_owner(descriptor, context)?;
        self.cache.lookup_transfer_asset_receipt(descriptor, context, &self.storage_owner)
    }
}

fn encode(value: &impl Serialize) -> Result<String, CoreError> { serde_json::to_string(value).map_err(|_| CoreError::InvalidContract) }
fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, CoreError> { serde_json::from_str(value).map_err(|_| CoreError::Conflict) }
fn json_error(_: serde_json::Error) -> &'static str { "pixel_room.appearance_cache_invalid" }
fn map_error(error: &'static str) -> CoreError { crate::server_pixel_room_appearance::transfer_source_error(error) }
