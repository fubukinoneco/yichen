import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { build } from "esbuild";
import { createBuildOptions, root } from "../frontend/config.mjs";

const require=createRequire(import.meta.url);
const {chromium}=require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
const output=resolve(process.argv[2] ?? resolve(root,".validation/winwin-guest-media-20261026/attachment-ui"));
await mkdir(output,{recursive:true});
const options=await createBuildOptions(output,{production:true,splitting:false});
const result=await build({...options,entryPoints:[resolve(root,"apps/yichen-desktop-ui/tests/fixtures/conversation-attachments-browser.tsx")],
  outdir:undefined,outfile:resolve(output,"fixture.js"),splitting:false,write:false,minify:false});
const files=new Map(result.outputFiles.map((file) => [file.path.split(/[\\/]/).at(-1),file]));
const server=createServer((request,response) => {
  const file=files.get(request.url?.slice(1));
  if (file) {response.setHeader("Content-Type",file.path.endsWith(".css") ? "text/css" : "text/javascript");response.end(file.contents);}
  else {response.setHeader("Content-Type","text/html; charset=utf-8");response.end('<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/fixture.css"></head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>');}
});
await new Promise((done) => server.listen(0,"127.0.0.1",done));
let browser;
const errors=[];
try {
  browser=await chromium.launch({channel:"msedge",headless:true});
  const page=await browser.newPage({viewport:{width:1180,height:850}});
  page.on("pageerror",(error) => errors.push(error.message));
  const png=Buffer.from((await page.evaluate(() => {
    const canvas=document.createElement("canvas");canvas.width=240;canvas.height=160;
    const paint=canvas.getContext("2d");paint.fillStyle="#278b69";paint.fillRect(0,0,240,160);
    paint.fillStyle="#ffffff";paint.fillRect(28,28,184,104);paint.fillStyle="#2d4053";
    paint.font="24px sans-serif";paint.textAlign="center";paint.fillText("LOCAL IMAGE",120,88);
    return canvas.toDataURL("image/png");
  })).split(",")[1],"base64");
  await page.route("http://yichen-attachment.localhost/**",async (route) => {
    const audio=route.request().resourceType()==="media";
    const wav=Buffer.alloc(44);wav.write("RIFF");wav.writeUInt32LE(36,4);wav.write("WAVEfmt ",8);wav.writeUInt32LE(16,16);
    wav.writeUInt16LE(1,20);wav.writeUInt16LE(1,22);wav.writeUInt32LE(8000,24);wav.writeUInt32LE(16000,28);
    wav.writeUInt16LE(2,32);wav.writeUInt16LE(16,34);wav.write("data",36);
    await route.fulfill({status:200,contentType:audio ? "audio/wav" : "image/png",
      body:audio ? wav : png});
  });
  await page.goto(`http://127.0.0.1:${server.address().port}`);
  await page.locator(".conversation-content-image img").waitFor();
  await page.waitForFunction(() => [...document.images].every((image) => image.complete && image.naturalWidth>0));
  assert.equal(await page.getByRole("button",{name:/另存为/}).count(),0);
  assert.equal(await page.evaluate(() => window.attachmentCalls.filter((row) => row.name.endsWith("file_download")).length),0);
  await page.getByRole("button",{name:"查看普通记录.txt",exact:true}).click();
  await page.getByRole("dialog",{name:"附件详情"}).waitFor();
  assert.equal(await page.evaluate(() => window.attachmentCalls.filter((row) => row.name.endsWith("file_download")).length),0,"opening details must not save");
  await page.getByRole("button",{name:"另存为普通记录.txt",exact:true}).click();
  assert.equal(await page.evaluate(() => window.attachmentCalls.filter((row) => row.name.endsWith("file_download")).length),1);
  await page.getByRole("button",{name:"关闭附件详情",exact:true}).click();
  await page.getByRole("button",{name:"查看合成音频.wav",exact:true}).click();
  await page.locator("dialog audio[controls]").waitFor();
  assert.equal(await page.locator("dialog audio").getAttribute("autoplay"),null);
  await page.getByRole("button",{name:"关闭附件详情",exact:true}).click();
  await page.getByRole("button",{name:"查看不执行的附件.html",exact:true}).click();
  assert.equal(await page.locator("dialog iframe,dialog object,dialog embed").count(),0);
  await page.getByRole("button",{name:"关闭附件详情",exact:true}).click();
  for (const [label,viewport] of [["desktop",{width:1180,height:850}],["mobile",{width:390,height:844}]]) {
    await page.setViewportSize(viewport);
    await page.getByRole("button",{name:"查看正常图片.png",exact:true}).click();
    await page.screenshot({path:resolve(output,`${label}-image-detail.png`)});
    assert(await page.evaluate(() => document.documentElement.scrollWidth<=innerWidth));
    assert(await page.locator("dialog").evaluate((node) => {const r=node.getBoundingClientRect();return r.left>=0 && r.right<=innerWidth && r.top>=0 && r.bottom<=innerHeight;}));
    await page.getByRole("button",{name:"关闭附件详情",exact:true}).click();
    await page.screenshot({path:resolve(output,`${label}-conversation.png`)});
  }
  const before=await page.evaluate(() => window.attachmentCalls.filter((row) => row.name.endsWith("preview_release")).length);
  await page.getByRole("button",{name:"关闭会话",exact:true}).click();
  await page.waitForFunction((count) => window.attachmentCalls.filter((row) => row.name.endsWith("preview_release")).length>count,before);
  await page.getByRole("button",{name:"打开会话",exact:true}).click();
  await page.locator(".conversation-content-image img").waitFor();
  await page.locator(".conversation-content-image img").evaluate((node) => node.dispatchEvent(new Event("error")));
  await page.getByRole("button",{name:"查看正常图片.png",exact:true}).click();
  const unavailable=page.getByRole("dialog",{name:"附件详情"}).getByRole("status");
  await unavailable.waitFor();assert.equal(await unavailable.textContent(),"图片暂不可用");
  assert.equal(await page.getByRole("button",{name:"另存为正常图片.png",exact:true}).count(),1,"failed passive preview must not remove the explicit details action");
  assert.equal(await page.evaluate(() => window.attachmentCalls.filter((row) => row.name.endsWith("file_download")).length),1,"a failed preview must not save or replay anything");
  await page.getByRole("button",{name:"关闭附件详情",exact:true}).click();
  assert.deepEqual(errors,[]);
  await writeFile(resolve(output,"evidence.json"),JSON.stringify({kind:"conversation_attachment_ui",status:"passed",
    scope:"Production React views with synthetic native preview port; no App/Data/transfer-owner certification",viewports:[1180,390],
    page_errors:errors,native_calls:await page.evaluate(() => window.attachmentCalls)},null,2));
  console.log(`conversation attachment UI passed: ${output}`);
} finally {await browser?.close();await new Promise((done) => server.close(done));}
