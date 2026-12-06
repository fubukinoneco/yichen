from pathlib import Path
import json
import subprocess

from core.beichen_hub import native_frontend


def test_confirmed_persona_appearance_updates_existing_surfaces_without_reload(tmp_path):
    root = Path(native_frontend.__file__).with_name("native_ui")
    source = (root / "shared.js").read_text(encoding="utf-8")
    source = source[source.index("const escapeHtml ="):source.index("const jsonBody =")]
    harness = "const source = " + json.dumps(source) + ";\n" + r"""
const assert=require('node:assert/strict'),vm=require('node:vm');
class Element {
  constructor(){this.value='unsaved input';this.attributes={};this.children={};}
  querySelector(selector){return this.children[selector]||null;}
  prepend(child){this.children['.'+child.className]=child;child.parent=this;}
  remove(){delete this.parent.children['.'+this.className];}
  removeAttribute(key){delete this[key];}
  setAttribute(key,value){this.attributes[key]=value;}
}
const head=new Element(),brand=new Element(),nav=new Element();
head.children.strong=new Element();head.children['.floatChatAvatar']=new Element();
brand.children.strong=new Element();
const fields={floatChatHead:head,floatChatText:new Element(),text:new Element(),personality:new Element()};
const context={byId:id=>fields[id],document:{
  querySelector:selector=>({'.brandLine':brand,nav}[selector]),
  createElement:()=>new Element()
}};
vm.runInNewContext('let assistantName="old",assistantAvatarAttr="";'+source+
  '\nglobalThis.update=updateAssistantAppearance;globalThis.state=()=>({assistantName,assistantAvatarAttr});',context);
context.update({ai_name:'New <name>',avatar_data_url:'data:image/png;base64,new'});
assert.equal(context.state().assistantName,'New <name>');
assert.equal(head.children.strong.textContent,'New <name>');
assert.equal(brand.children.strong.textContent,'yichen / New <name>');
assert.equal(brand.children['.brandAvatar'].src,'data:image/png;base64,new');
assert.equal(head.children['.floatChatAvatar'].src,'data:image/png;base64,new');
assert.equal(fields.floatChatText.placeholder,'向 New <name> 发送消息');
assert.equal(fields.text.placeholder,'输入发送给 New <name> 的当前消息');
assert.equal(nav.attributes['aria-label'],'New <name>页面');
for(const id of ['floatChatText','text','personality'])assert.equal(fields[id].value,'unsaved input');
context.update({ai_name:'Without avatar',avatar_data_url:null});
assert.equal(context.state().assistantAvatarAttr,'');
assert.equal(head.children['.floatChatAvatar'].src,undefined);
assert.equal(brand.children['.brandAvatar'],undefined);
assert.equal(fields.personality.value,'unsaved input');
"""
    script = tmp_path / "persona_appearance.cjs"
    script.write_text(harness, encoding="utf-8")
    completed = subprocess.run(["node", str(script)], capture_output=True, text=True)
    assert completed.returncode == 0, completed.stderr
