from __future__ import annotations

from pathlib import Path
import subprocess

from core.beichen_hub import native_frontend


def test_structured_table_fields_do_not_expose_generic_json_editor(tmp_path: Path) -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    source = (root / "table-fields.js").read_text(encoding="utf-8")

    assert "JSON.stringify" not in source
    assert "JSON.parse" not in source
    assert "objective_identity_attributes" in source and "identity-map" in source
    assert "channel_identities" in source and "channel-patches" in source
    assert "person_relationships" in source and "person-edges" in source
    assert "function renderXingshiRelationshipStructuredEditor" in source
    assert "function readXingshiRelationshipStructuredEditor" in source
    assert "function renderXingshiFormalMemoryZonesEditor" in source

    harness = tmp_path / "table-fields-test.js"
    harness.write_text(
        "const escapeHtml=value=>String(value??'').replaceAll('&','&amp;').replaceAll('<','&lt;');\n"
        + source
        + """
const tags=BeichenTableFields.parseList('alpha, beta\\ngamma，delta');
if(tags.join('|')!=='alpha|beta|gamma|delta')throw new Error('list parsing failed');
const identity=BeichenTableFields.render('objective_identity_attributes',{'real_name':'<Alice>'});
if(!identity.includes('data-x-map-row')||identity.includes('<Alice>'))throw new Error('identity rendering failed');
const channels=BeichenTableFields.render('channel_identities',[],{currentIndex:{hash_key:'account'}});
if(!channels.includes('data-x-channel-rows')||!channels.includes('hash_key'))throw new Error('channel rendering failed');
const edges=BeichenTableFields.render('person_relationships',[{target_person_id:'PID_B',relation_labels:['同事'],source_refs:['M01_1']}]);
if(!edges.includes('data-x-edge-row')||!edges.includes('PID_B'))throw new Error('edge rendering failed');
const opaque=BeichenTableFields.renderReadonly({actor:{kind:'user'},proofs:['M01_1']});
if(!opaque.includes('xStructuredReadonly')||opaque.includes('[object Object]'))throw new Error('readonly structure failed');
const input=value=>({value});
const row=fields=>({querySelector:selector=>fields[selector]});
const host=(field,kind,rows,list='')=>({dataset:{xStructuredField:field,xStructuredKind:kind},
  querySelector:selector=>selector==='[data-x-list]'?input(list):null,
  querySelectorAll:()=>rows});
const identityValue=BeichenTableFields.read(host('objective_identity_attributes','identity-map',[
  row({'[data-x-map-key]':input('real_name'),'[data-x-map-value]':input('Alice')})
]),'objective_identity_attributes');
if(identityValue.real_name!=='Alice')throw new Error('identity read failed');
const emptyIdentity=BeichenTableFields.read(host('objective_identity_attributes','identity-map',[]),'objective_identity_attributes');
if(Object.keys(emptyIdentity).length)throw new Error('unknown objective identity must remain empty');
const grouped=BeichenTableFields.renderChannels({yichen:{account_ids:[{account_id:'device-one'},{account_id:'device-two'}],nicknames:['<Alias>','Alias 2'],attributes:{avatar:['https://example.invalid/avatar']}}});
if(!grouped.includes('易辰框架')||!grouped.includes('device-one')||!grouped.includes('device-two')||grouped.includes('<Alias>'))throw new Error('grouped channels rendering failed');
if(grouped.indexOf('身份 ID')>grouped.indexOf('昵称'))throw new Error('account IDs must be the first channel field');
const channelRow=row({'[data-x-channel-action]':input('upsert'),'[data-x-ingress-domain]':input('external_channel'),
  '[data-x-stable-endpoint]':input('qq:10000'),'[data-x-channel-account]':input('20000'),
  '[data-x-channel-nicknames]':input('Alias 1\\nAlias 2\\nAlias 1')});
const attributeRow=row({'[data-x-attribute-key]':input('avatar'),'[data-x-attribute-values]':input('data:image/png;base64,AAA\\nhttps://example.invalid/avatar')});
channelRow.querySelectorAll=()=>[attributeRow];
const channelValue=BeichenTableFields.read(host('channel_identities','channel-patches',[channelRow]),'channel_identities');
if(channelValue[0].channel_account_id!=='20000'||channelValue[0].nicknames.length!==2||channelValue[0].attributes.avatar.length!==2)throw new Error('multi-value channel metadata failed');
if(channelValue[0].attributes.avatar[0]!=='data:image/png;base64,AAA')throw new Error('attribute commas must be preserved');
const referenceOnly=row({'[data-x-channel-action]':input('upsert'),'[data-x-ingress-domain]':input(''),
  '[data-x-stable-endpoint]':input(''),'[data-x-channel-account]':input(''),
  '[data-x-channel-nicknames]':input('Alias without an account')});
let referenceRejected=false;
try{BeichenTableFields.read(host('channel_identities','channel-patches',[referenceOnly]),'channel_identities');}
catch(error){referenceRejected=error.message.includes('渠道账号');}
if(!referenceRejected)throw new Error('reference-only edits must not disappear silently');
if(BeichenTableFields.read(host('tags','string-list',[],''),'tags')!==null)throw new Error('empty tags must be omitted');
const edgeValue=BeichenTableFields.read(host('person_relationships','person-edges',[
  row({'[data-x-target-person]':input('PID_B'),'[data-x-relation-labels]':input('同事,朋友'),'[data-x-edge-source-refs]':input('M01_1')})
]),'person_relationships');
if(edgeValue[0].relation_labels.length!==2||edgeValue[0].source_refs[0]!=='M01_1')throw new Error('edge read failed');
const self = { record_id: XINGSHI_BEICHEN_SELF_PID, person_id: XINGSHI_BEICHEN_SELF_PID,
  objective_identity_attributes: {display_name:'<Assistant>'},
  channel_identities: {[XINGSHI_BEICHEN_SELF_CHANNEL]: {nicknames:['Nick']}} };
const ownMarkup = renderXingshiSelfRelationshipEditor(self);
if(!isXingshiBeichenSelf(self)||!ownMarkup.includes('data-x-self-nicknames')||ownMarkup.includes('<Assistant>')||
    ownMarkup.includes('data-x-edge-row')||ownMarkup.includes('data-x-map-key'))throw new Error('self editor exposes protected fields');
const ownScope = {querySelector:selector=>selector==='[data-x-self-nicknames]'?input(''):
  selector==='[data-x-structured-field="channel_identities"]'?host('channel_identities','channel-patches',[]):null};
const ownPatch = readXingshiSelfRelationshipEditor(ownScope,self).channel_identities[0];
if(ownPatch.channel_account_id!=='beichen:self'||ownPatch.nicknames.length!==0||ownPatch.action!=='upsert')throw new Error('self nickname clearing failed');
""",
        encoding="utf-8",
    )
    subprocess.run(["node", str(harness)], check=True, capture_output=True, text=True)


def test_structured_field_assets_are_small_and_split() -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    script = root / "table-fields.js"
    style = root / "table-fields.css"

    assert script.is_file() and style.is_file()
    assert sum(asset.stat().st_size for asset in (script, style)) < 40_000
