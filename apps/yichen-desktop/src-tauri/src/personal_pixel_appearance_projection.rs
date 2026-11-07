use super::*;
use crate::pixel_ai_appearance_cache::PersonalAppearanceManifest;
use yichen_contracts::PersonalAppearanceTransferBinding;
use yichen_transfer::core::{CoreError,TransferSource};

pub(crate) const PERSONAL_DESCRIBE:&str="pixel_room.personal_appearance.describe";
pub(crate) const PERSONAL_MANIFEST_READ:&str="pixel_room.personal_appearance.manifest.read";
pub(crate) const PERSONAL_ASSET_READ:&str="pixel_room.personal_appearance.asset.read";
pub(crate) fn is_personal_appearance_read(operation:&str)->bool{matches!(operation,PERSONAL_DESCRIBE|PERSONAL_MANIFEST_READ|PERSONAL_ASSET_READ)}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonalAppearanceSourceRead {pub source_ref:PdiSoftwareSourceRefV1}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestRead {source_ref:PdiSoftwareSourceRefV1,content_version:String,byte_offset:usize,max_bytes:usize,known_version:Option<String>}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonalAppearanceAssetRead {pub source_ref:PdiSoftwareSourceRefV1,pub content_version:String,pub asset_id:String,
    pub byte_offset:u64,pub max_bytes:u32,pub known_sha256:Option<String>}

/// This is an existing native IPC read, not a remote capability. The selected
/// trusted workspace is verified natively before the original PDI/H2 clients.
pub(super) fn read_native_peer(app:&AppHandle,scope:&AuthenticatedInterconnectScope,workspace:&str,operation:&str,args:&Value)
    ->Result<Value,&'static str>{
    let identity=app.state::<DesktopIdentityState>();identity.check_interconnect_scope(scope)?;
    let workspaces=app.state::<crate::workspace_directory::DesktopWorkspaceState>();
    let (remote_scope,page)=workspaces.capture_remote_scope(&scope.native.personal_workspace_id,workspace,true)?;
    if !page.is_some_and(|page|page.kind==yichen_contracts::WorkspaceEntryKind::TrustedDevice){return Err("remote.resource_binding_invalid");}
    let target=crate::interconnect_runtime::pdi_client::capture_verified_target(app,scope,workspace)?;
    let source:PdiSoftwareSourceRefV1=serde_json::from_value(args["source_ref"].clone()).map_err(|_|"remote.capability_arguments_invalid")?;
    let host=PdiHostSourceRefV1 {person_id:target.owner_person_id().into(),device_id:target.owner_device_id().into(),source_workspace_id:target.workspace_id().into()};
    crate::interconnect_runtime::pdi_client::with_remote_appearance_transport(app,scope,&target,|capture,exchange,current,commit_current|{
    let result=(||->Result<Value,&'static str>{
    let manifest=crate::interconnect_runtime::appearance_binary_client::fetch_personal_manifest(capture,&source,exchange,current).map_err(client_failure)?;
    let cache=crate::server_pixel_room_appearance::cache_for_profile(&scope.profile)?;
    cache.install_personal_manifest(&host,&manifest,false)?;
    let result=match operation{
        PERSONAL_DESCRIBE=>{let _:PersonalAppearanceSourceRead=decode(args)?;let mut value=manifest.describe(0)?;
            value["host_source_ref"]=serde_json::to_value(&host).map_err(|_|"pixel_room.invalid_payload")?;value}
        PERSONAL_MANIFEST_READ=>{let read:ManifestRead=decode(args)?;
            if read.source_ref!=source||read.content_version!=manifest.content_version{return Err("pixel_room.appearance_version_conflict");}
            manifest.read_fragment(read.byte_offset,read.max_bytes,read.known_version.as_deref())?}
        PERSONAL_ASSET_READ=>{
            let read:PersonalAppearanceAssetRead=decode(args)?;
            if read.content_version!=manifest.content_version{return Err("pixel_room.appearance_version_conflict");}
            let binding=PersonalAppearanceTransferBinding {host_source_ref:host.clone(),source_ref:source.clone(),content_version:manifest.content_version.clone(),
                asset:manifest.assets.iter().find(|asset|asset.asset_id==read.asset_id).cloned().ok_or("remote.resource_not_found")?};
            if read.byte_offset>binding.asset.byte_length||read.max_bytes==0||read.max_bytes as usize>crate::pixel_ai_appearance_cache::PART_BYTES{return Err("remote.capability_arguments_invalid");}
            let cached=match cache.personal_verified_blob(&binding){Ok(_)=>true,Err("pixel_room.appearance_upload_incomplete")=>false,Err(code)=>return Err(code)};
            let operation=crate::interconnect_runtime::appearance_binary_client::personal_receiver_operation(&binding,&scope.native.personal_workspace_id,&scope.native.device_id)?;
            let pending=cache.personal_receiver_intake(&scope.native.personal_workspace_id,&binding.source_id().map_err(|_|"pixel_room.appearance_invalid")?,&operation)
                .map_err(crate::interconnect_runtime::appearance_binary_client::personal_control_error)?.is_some();
            if !cached||pending&&read.byte_offset==0{
                crate::interconnect_runtime::appearance_binary_client::download_personal_asset(app,capture,&manifest,&read.asset_id,exchange,current,commit_current)
                    .map_err(client_failure)?;
            }
            let range=if read.known_sha256.as_deref()==Some(&binding.asset.sha256){Value::Null}else{cache.personal_blob_range(&binding,read.byte_offset,read.max_bytes)?};
            json!({"source_ref":source,"content_version":manifest.content_version,"asset_id":binding.asset.asset_id,
                "sha256":binding.asset.sha256,"byte_length":binding.asset.byte_length,"cached":read.known_sha256.as_deref()==Some(&binding.asset.sha256),"range":range,"cache_hit":cached})
        }
        _=>return Err("remote.unsupported_operation"),
    };
    // No identity/Host/global lock was held across control or H2 I/O.
    current()?;workspaces.check_remote_scope(&remote_scope)?;
    let _native=identity.enter_interconnect_commit(scope)?;commit_current()?;Ok(result)
    })();
    result.map_err(|code|(code,matches!(code,"transfer.effect_uncertain"|"remote.mutation_effect_uncertain")))
    }).map_err(client_failure)
}
fn client_failure((code,unknown):(&'static str,bool))->&'static str{if unknown{"transfer.effect_uncertain"}else{code}}

/// A native capture, never serde input. The roster is consulted once per
/// source capture; subsequent ranges use the original prepared trust fence.
#[derive(Clone)]
pub(crate) struct PersonalAppearanceProjectionSource {
    app:AppHandle,scope:AuthenticatedInterconnectScope,key:SourceKey,cache:Arc<AppearanceCache>,manifest:PersonalAppearanceManifest,
}
impl PartialEq for PersonalAppearanceProjectionSource{
    fn eq(&self,other:&Self)->bool{self.scope.epoch==other.scope.epoch&&self.key==other.key&&self.manifest.content_version==other.manifest.content_version}
}
impl Eq for PersonalAppearanceProjectionSource{}
pub(crate) type PersonalAppearanceProjectionProvider=Arc<dyn Fn(&str,&PdiSoftwareSourceRefV1)->Result<PersonalAppearanceProjectionSource,&'static str>+Send+Sync>;
pub(crate) fn personal_appearance_projection_provider(app:AppHandle)->PersonalAppearanceProjectionProvider{
    Arc::new(move |owner,source|{
        let identity=app.state::<DesktopIdentityState>();let scope=identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        if scope.native.owner_person_id!=owner{return Err("pixel_room.source_owner_mismatch");}
        capture(&app,&scope,source)
    })
}
fn capture(app:&AppHandle,scope:&AuthenticatedInterconnectScope,source:&PdiSoftwareSourceRefV1)->Result<PersonalAppearanceProjectionSource,&'static str>{
    let runtime=app.state::<crate::interconnect_runtime::DesktopInterconnectState>();
    let publication=crate::interconnect_runtime::pdi::enter_server_pdi_projection(&runtime)?;
    crate::interconnect_runtime::pdi::require_server_pdi_projection_unfenced(app,scope,&publication)?;
    let key=source_key(&roster(app,scope)?,source)?;
    let cache=Arc::new(crate::server_pixel_room_appearance::cache_for_profile(&scope.profile)?);
    let manifest=cache.active_personal_manifest(&key.host,source)?.ok_or("pixel_room.appearance_not_published")?;
    let result=PersonalAppearanceProjectionSource {app:app.clone(),scope:scope.clone(),key,cache,manifest};
    result.check_native_source_unfenced()?;Ok(result)
}
impl PersonalAppearanceProjectionSource{
    pub(crate) fn host_ref(&self)->&PdiHostSourceRefV1{&self.key.host}
    pub(crate) fn manifest(&self)->&PersonalAppearanceManifest{&self.manifest}
    pub(crate) fn server_context(&self,session:&yichen_contracts::ServerSessionEstablished)->Result<yichen_contracts::AuthenticatedTransferContext,&'static str>{
        self.with_projection_read(|code|code,||{
            self.check_native_source_unfenced()?;
            crate::server_pixel_room_appearance::original_server_transfer_context(&self.scope.epoch,session).map_err(|_|"remote.authenticated_session_binding_invalid")
        })
    }
    pub(crate) fn binding(&self,version:&str,asset:&str)->Result<PersonalAppearanceTransferBinding,&'static str>{
        if self.manifest.content_version!=version{return Err("pixel_room.appearance_version_conflict");}
        Ok(PersonalAppearanceTransferBinding {host_source_ref:self.key.host.clone(),source_ref:self.key.source.clone(),content_version:version.into(),
            asset:self.manifest.assets.iter().find(|item|item.asset_id==asset).cloned().ok_or("remote.resource_not_found")?})
    }
    fn with_projection_read<T,E>(&self,map_error:impl Fn(&'static str)->E,effect:impl FnOnce()->Result<T,E>)->Result<T,E>{
        let runtime=self.app.state::<crate::interconnect_runtime::DesktopInterconnectState>();
        let publication=crate::interconnect_runtime::pdi::enter_server_pdi_projection(&runtime).map_err(&map_error)?;
        crate::interconnect_runtime::pdi::require_server_pdi_projection_unfenced(&self.app,&self.scope,&publication).map_err(map_error)?;
        effect()
    }
    // Caller owns the publication read fence; never reacquire it after a
    // writer queues, and never query exposure while holding identity/trust.
    fn check_native_source_unfenced(&self)->Result<(),&'static str>{
        let runtime=self.app.state::<crate::interconnect_runtime::DesktopInterconnectState>();let trust=runtime.source_projection_trust();
        let prepared=trust.prepare_source_projection_read(&self.scope.profile,&self.key.host,&self.key.source)?;
        let identity=self.app.state::<DesktopIdentityState>();let _native=identity.enter_interconnect_commit(&self.scope)?;
        let _source=trust.enter_source_projection_read(&prepared)?;Ok(())
    }
    pub(crate) fn current(&self,binding:&PersonalAppearanceTransferBinding)->Result<(),CoreError>{
        self.with_projection_read(error,||self.current_unfenced(binding))
    }
    fn current_unfenced(&self,binding:&PersonalAppearanceTransferBinding)->Result<(),CoreError>{
        if binding.host_source_ref!=self.key.host||binding.source_ref!=self.key.source
            ||self.binding(&binding.content_version,&binding.asset.asset_id).map_err(error)?!=*binding{return Err(CoreError::Conflict);}
        let active=self.cache.active_personal_manifest(&self.key.host,&self.key.source).map_err(error)?.ok_or(CoreError::Revoked)?;
        if active!=self.manifest{return Err(CoreError::Conflict);}
        self.check_native_source_unfenced().map_err(error)
    }
    pub(crate) fn source(&self,binding:&PersonalAppearanceTransferBinding)->Result<Box<dyn TransferSource+Send>,CoreError>{
        let inner=self.with_projection_read(error,||{
            self.current_unfenced(binding)?;self.cache.personal_blob_source(binding)
        })?;
        Ok(Box::new(ProjectionBlobSource {projection:self.clone(),binding:binding.clone(),inner}))
    }
    /// Prepare runs before native/SQL locks. The callback rechecks the original
    /// Server session and export under its state fence before the cache fence.
    pub(crate) fn with_native_source_fence<T>(&self,binding:&PersonalAppearanceTransferBinding,effect:impl FnOnce()->Result<T,CoreError>)->Result<T,CoreError>{
        self.with_projection_read(error,||{
        self.current_unfenced(binding)?;
        let runtime=self.app.state::<crate::interconnect_runtime::DesktopInterconnectState>();let trust=runtime.source_projection_trust();
        let prepared=trust.prepare_source_projection_read(&self.scope.profile,&self.key.host,&self.key.source).map_err(error)?;
        let identity=self.app.state::<DesktopIdentityState>();let _native=identity.enter_interconnect_commit(&self.scope).map_err(error)?;
        let _source=trust.enter_source_projection_read(&prepared).map_err(error)?;effect()
        })
    }
    pub(crate) fn with_active_version<T>(&self,binding:&PersonalAppearanceTransferBinding,effect:impl FnOnce()->Result<T,CoreError>)->Result<T,CoreError>{
        if binding.host_source_ref!=self.key.host||binding.source_ref!=self.key.source{return Err(CoreError::Conflict);}
        self.cache.with_personal_active_version(&self.key.host,&self.key.source,&binding.content_version,effect)
    }
    pub(crate) fn register_checkpoint(&self,descriptor:&yichen_contracts::UnifiedTransferDescriptor,context:&yichen_contracts::AuthenticatedTransferContext,
        request_sha:&str,binding:&PersonalAppearanceTransferBinding,source:&dyn TransferSource,guard:&dyn yichen_transfer::core::AuthorizationGuard,now:u64)->Result<(),CoreError>{
        self.current(binding)?;self.cache.register_personal_source_checkpoint(descriptor,context,request_sha,binding,source,guard,now)
    }
    pub(crate) fn check_checkpoint(&self,descriptor:&yichen_contracts::UnifiedTransferDescriptor,context:&yichen_contracts::AuthenticatedTransferContext,
        request_sha:&str,binding:&PersonalAppearanceTransferBinding)->Result<(),CoreError>{
        self.current(binding)?;self.cache.check_personal_source_checkpoint(descriptor,context,request_sha,binding)
    }
    pub(crate) fn read(&self,operation:&str,arguments:&Value)->Result<Value,&'static str>{
        self.with_projection_read(|code|code,||self.read_unfenced(operation,arguments))
    }
    fn read_unfenced(&self,operation:&str,arguments:&Value)->Result<Value,&'static str>{
        self.check_native_source_unfenced()?;
        match operation{
            PERSONAL_DESCRIBE=>{
                let request:PersonalAppearanceSourceRead=decode(arguments)?;
                if request.source_ref!=self.key.source{return Err("pixel_room.source_owner_mismatch");}
                self.manifest.describe(0)
            }
            PERSONAL_MANIFEST_READ=>{
                let request:ManifestRead=decode(arguments)?;
                if request.source_ref!=self.key.source||request.content_version!=self.manifest.content_version{return Err("pixel_room.appearance_version_conflict");}
                self.manifest.read_fragment(request.byte_offset,request.max_bytes,request.known_version.as_deref())
            }
            PERSONAL_ASSET_READ=>{
                let request:PersonalAppearanceAssetRead=decode(arguments)?;let binding=self.binding(&request.content_version,&request.asset_id)?;
                if request.source_ref!=self.key.source||request.byte_offset>binding.asset.byte_length||request.max_bytes==0
                    ||request.max_bytes as usize>crate::pixel_ai_appearance_cache::PART_BYTES{return Err("remote.capability_arguments_invalid");}
                self.current_unfenced(&binding).map_err(|_|"pixel_room.source_owner_mismatch")?;
                if request.known_sha256.as_deref()!=Some(&binding.asset.sha256){return Err("transfer.binary_required");}
                Ok(json!({"source_ref":self.key.source,"content_version":binding.content_version,"asset_id":binding.asset.asset_id,
                    "sha256":binding.asset.sha256,"byte_length":binding.asset.byte_length,"cached":true,"range":null}))
            }
            _=>Err("remote.unsupported_operation"),
        }
    }
}

// The cache source is byte-only. A captured Server source must retain the
// publication fence through each actual byte read, not just its authorization.
struct ProjectionBlobSource {
    projection:PersonalAppearanceProjectionSource,
    binding:PersonalAppearanceTransferBinding,
    inner:Box<dyn TransferSource+Send>,
}
impl TransferSource for ProjectionBlobSource {
    fn describe(&self)->Result<yichen_transfer::core::SourceSnapshot,CoreError>{
        self.projection.with_native_source_fence(&self.binding,||self.inner.describe())
    }
    fn read_chunk(&mut self,object:&yichen_contracts::TransferObjectRef,offset:u64,length:u32)->Result<Vec<u8>,CoreError>{
        let projection=&self.projection;let binding=&self.binding;let inner=&mut self.inner;
        projection.with_native_source_fence(binding,||inner.read_chunk(object,offset,length))
    }
}
fn error(code:&'static str)->CoreError{crate::server_pixel_room_appearance::transfer_source_error(code)}

/// Dedicated local-owner IPC only. Remote resource composition never calls
/// this byte path; its ASSET_READ is a metadata ACK after original H2 receipt.
pub(super) fn read_native_owner(app:&AppHandle,scope:&AuthenticatedInterconnectScope,operation:&str,arguments:&Value)->Result<Value,&'static str>{
    let source:PdiSoftwareSourceRefV1=serde_json::from_value(arguments.get("source_ref").cloned().ok_or("remote.capability_arguments_invalid")?)
        .map_err(|_|"remote.capability_arguments_invalid")?;
    let host=PdiHostSourceRefV1 {person_id:scope.native.owner_person_id.clone(),device_id:scope.native.device_id.clone(),source_workspace_id:scope.native.personal_workspace_id.clone()};
    let runtime=app.state::<crate::interconnect_runtime::DesktopInterconnectState>();let trust=runtime.source_projection_trust();
    let prepared=trust.prepare_source_projection_read(&scope.profile,&host,&source)?;
    let cache=crate::server_pixel_room_appearance::cache_for_profile(&scope.profile)?;
    let manifest=cache.active_personal_manifest(&host,&source)?.ok_or("pixel_room.appearance_not_published")?;
    let result=match operation{
        PERSONAL_DESCRIBE=>{let request:PersonalAppearanceSourceRead=decode(arguments)?;
            if request.source_ref!=source{return Err("pixel_room.source_owner_mismatch");}manifest.describe(0)?}
        PERSONAL_MANIFEST_READ=>{let request:ManifestRead=decode(arguments)?;
            if request.source_ref!=source||request.content_version!=manifest.content_version{return Err("pixel_room.appearance_version_conflict");}
            manifest.read_fragment(request.byte_offset,request.max_bytes,request.known_version.as_deref())?}
        PERSONAL_ASSET_READ=>{let request:PersonalAppearanceAssetRead=decode(arguments)?;
            if request.source_ref!=source||request.content_version!=manifest.content_version{return Err("pixel_room.appearance_version_conflict");}
            let binding=PersonalAppearanceTransferBinding {host_source_ref:host,source_ref:source.clone(),content_version:request.content_version,
                asset:manifest.assets.iter().find(|asset|asset.asset_id==request.asset_id).cloned().ok_or("remote.resource_not_found")?};
            let range=cache.personal_blob_range(&binding,request.byte_offset,request.max_bytes)?;
            json!({"source_ref":source,"content_version":binding.content_version,"asset_id":binding.asset.asset_id,"sha256":binding.asset.sha256,
                "byte_length":binding.asset.byte_length,"cached":false,"range":range})}
        _=>return Err("remote.unsupported_operation"),
    };
    let identity=app.state::<DesktopIdentityState>();let _native=identity.enter_interconnect_commit(scope)?;
    let _source=trust.enter_source_projection_read(&prepared)?;Ok(result)
}
