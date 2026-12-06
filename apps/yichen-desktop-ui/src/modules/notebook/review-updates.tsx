import React from 'react';
import { AlertCircle, FileCheck2 } from 'lucide-react';

const sources={
  office:'https://learn.microsoft.com/en-us/office/compatibility/office-file-format-reference',
  pdf:'https://support.microsoft.com/en-us/word/opening-pdfs-in-word',
  wps:'https://open.wps.cn/documents/app-integration-dev/docs-center/online-preview-edit/format',
  wpsPdf:'https://www.wps.com/office/pdf/',
  onlyoffice:'https://helpcenter.onlyoffice.com/docs/userguides/document_editor/supportedformats.aspx',
  markdown:'https://spec.commonmark.org/0.31.2/',
  encoding:'https://support.microsoft.com/en-us/word/choose-text-encoding-when-you-open-and-save-files',
  mammoth:'https://github.com/mwilliamson/mammoth.js',
  engine:'https://github.com/ONLYOFFICE/DocumentServer',
  saving:'https://api.onlyoffice.com/docs/docs-api/get-started/how-it-works/saving-file',
  collabora:'https://sdk.collaboraonline.com/CO-SDK-manual.pdf',
  collaboraLicense:'https://www.collaboraonline.com/terms/collabora-online-mplv2/',
};
const Link=({href,children}:{href:string;children:React.ReactNode})=><a href={href} target="_blank" rel="noreferrer">{children}</a>;

const formats=[
  {name:'TXT',kind:'纯文本',open:'按原始编码读取。纸张只是阅读或打印投影。',edit:'首期目标：直接编辑与原格式保存。',limit:'保留编码、BOM 和换行；禁用字体、图片等无法写回 TXT 的富文本操作。'},
  {name:'MD',kind:'Markdown',open:'原文与渲染视图并存，不强制转成分页富文本。',edit:'首期目标：源码编辑，支持已识别语法的编辑辅助。',limit:'原始文本是事实。保留未知方言、代码、相对链接；不让 HTML 中转重写整份原文。'},
  {name:'DOCX',kind:'文字文档',open:'由文字处理引擎解释原文件的版式与文档部件。',edit:'首期目标：原格式编辑与保存。',limit:'须验收节、页眉页脚、样式、域、批注、修订及嵌入对象。现有 DOCX 导出能力不能证明导入往返保真。'},
  {name:'DOC',kind:'旧式二进制文字',open:'需要明确支持该二进制格式的引擎。',edit:'属于首期兼容审查；仅在引擎能安全读写原格式时放开。',limit:'转成 DOCX 再编辑必须另存为转换副本。若仅能提取文字，不称为原格式打开。'},
  {name:'WPS',kind:'必须识别实际格式',open:'不能仅依据扩展名判断。',edit:'首期兼容目标；原格式编辑能力必须逐种容器验证。',limit:'金山 WPS 文字与 Microsoft Works 可使用相同后缀；支持其中一种不等于支持另一种。'},
  {name:'XLS / XLSX / ET',kind:'电子表格',open:'工作簿、工作表、单元格与公式保持表格模型。',edit:'用户已确认：首期包含完整表格编辑。',limit:'使用独立表格引擎。验收公式计算、引用、数字格式、图表、筛选及多工作表；不得导成正文表格冒充支持。'},
  {name:'PPT / PPTX / DPS',kind:'演示文稿',open:'保留幻灯片、母版、备注及放映模型。',edit:'用户已确认：首期包含完整演示编辑。',limit:'使用独立演示引擎。验收版式、文本框、母版、主题、图表、媒体及动画；图片预览不等于编辑。'},
  {name:'PDF',kind:'固定版式',open:'直接渲染原 PDF，不先转换为 Word。',edit:'本模块按用户决定：只读。',limit:'禁用内容修改、批注、填表、画笔、删除页面等写操作。保留翻页、缩放、搜索，以及权限允许的复制和打印。'},
  {name:'RTF / ODT / CSV / HTML',kind:'补充格式',open:'分别探测，不因后缀常见就默认为支持。',edit:'后续扩展能力，未在本轮承诺完整编辑。',limit:'CSV 不是完整工作簿；HTML 预览须禁用脚本和默认外部资源加载。不能静默降级后覆盖源文件。'},
];

export function UpdatedReview({section}:{section:'templates'|'formats'}){
  return section==='templates'?<TemplateAudit/>:<FormatAudit/>;
}

function TemplateAudit(){
  const findings=[
    ['全局与本文操作混在一起','已调整','文档库收纳新建、列表、模板与模块设置；左侧只展示当前文档的目录和活页。编辑区不再兼任文件管理器。'],
    ['文本命令过密，状态不随选区变化','已调整','按开始、插入、布局、查看分组；字体、段落样式、行距使用当前选区状态。表格命令只在表格上下文中可用。'],
    ['只读只是隐藏正文工具栏','已修正','保留工具栏并禁用编辑命令；编辑器、快捷键和对象面板同时锁定。切换活页不解除阅读状态，搜索仍可用。'],
    ['填写控件中的内容被漏掉','已修正','补齐支持的 control.value 遍历；正常文字、对象、阅读、机械输出和 DOCX 导出不能各认一套内容。未知模块私有载荷仍保持不透明。'],
    ['模板可带出缺失目标的活页引用','已修正','模型层阻止不自包含的活页引用，不只依赖界面判断；覆盖页眉页脚、表格、控件和已知语义块子元素。'],
    ['一个损坏模板阻断全部文档启动','已隔离','无效模板不加载，但保留原记录；正常文档继续打开，模板库单独显示警告。不自动删除或“修复”原数据。'],
    ['模板缺少预览，删除立即生效','已改善','内容模板可查看实际内容概览和纸张属性；从模板新建与删除分开。移除模板前确认，已有实例不受影响。'],
    ['模板追加与自然续页混淆','已分开','自然输入只产生空白续页；纸张右上角“新增下一页”从新页追加完整模板页组。当前支持真实页组拓印，固定层、填写层、正文区域及重复绑定仍未完成。'],
    ['长填写内容与固定底稿碰撞','待设计验证','普通表格行增长不证明固定页模板已解决。续页位置、固定对象避让及无法容纳时的提示仍需原型裁决。'],
    ['复杂文档的输入与无损性','待样本验收','中文输入法、跨页长表格、跨软件粘贴及第三方文档属性不能靠按钮存在就算完成。保持实测清单。'],
  ];
  return <article className="review-surface" aria-label="模板与可用性审查">
    <header className="review-heading"><h1>工作区与模板审查</h1><p>本轮既审查页面原型的使用方式，也审查内容模板的保存边界。修复已知缺陷，不用引导文案掩盖缺失功能。</p><div className="review-meta"><span>2026-10-23</span><span>界面调整与源码审查</span></div></header>
    <section className="review-section"><h2>一项操作，一个归属</h2><div className="model-diagram"><div className="model-root"><FileCheck2 size={20}/><strong>同一个模块，不同的工作范围</strong></div><div className="model-branches"><div><h3>全局子页面</h3><p>文档列表、新建、打开、保存、导出、文档属性、内容模板和模块设置。</p><small>从顶栏进入，不占用正文侧栏。</small></div><div><h3>当前文档</h3><p>左侧导航，顶部编辑命令和文档属性入口，右侧日志、评论与定位注释。</p><small>阅读状态保留位置与命令，修改能力统一禁用。</small></div></div></div></section>
    <section className="review-section"><h2>问题与处理</h2><div className="audit-table"><table><thead><tr><th>发现</th><th>状态</th><th>处理与边界</th></tr></thead><tbody>{findings.map(([issue,state,resolution])=><tr key={issue}><td>{issue}</td><td>{state}</td><td>{resolution}</td></tr>)}</tbody></table></div></section>
    <section className="review-section"><h2>引导不再靠常驻说明占用纸张</h2><p>常用操作使用熟悉的分组和名称；不可用命令保留位置并明确禁用；空目录、空模板库提供对应动作。模板先预览，再创建独立实例；删除前说明影响。复杂格式和未完成功能集中在审查页，不把工作区变成说明书。</p><p>“目录”现在是真正的定位入口，不是只列出几个标题。活页导航保留来源和未定位状态，避免用户把缺少锚点误认为内容已被删除。</p></section>
    <section className="review-section"><h2>下一步不是继续堆模板</h2><p>先用实际长例句、跨页表格和固定底稿验证每页规则。固定对象不移动、填写无限增长、所有内容不跨区域，这三件事不能同时无条件成立。用户尚未裁决的续接策略继续保留为问题，不写成正式要求。</p></section>
  </article>;
}

function FormatAudit(){
  return <article className="review-surface" aria-label="文件格式兼容审查">
    <header className="review-heading"><h1>打开原文件，而不是只导入文字</h1><p>合并查看器与编辑器是统一工作入口，不是把所有文件压进同一种正文数据。每种格式必须分别证明能查看、能编辑、能保存原格式，以及保留到什么程度。</p><div className="review-meta"><span>2026-10-23</span><span>首期包含表格与演示完整编辑</span><span>外部格式尚未接入本 HTML</span></div></header>
    <section className="review-section"><div className="audit-note"><AlertCircle size={20}/><span>本 HTML 目前只能打开本版原生测试快照。可以导出 DOCX、TXT 和打印 PDF，但这不代表已支持这些外部文件的直接打开或往返编辑。以下是能力审查与首期目标，不是现有功能列表。</span></div></section>
    <section className="review-section"><h2>Office / WPS 的实际区别</h2><p>微软按 Word、Excel、PowerPoint 分别列出支持格式；它们不是同一个富文本编辑器。旧 DOC 是二进制文件，DOCX 是 XML 容器，不能只改扩展名互换。<Link href={sources.office}>微软格式参考</Link></p><p>Word 打开 PDF 编辑时会建立转换副本并尝试重建布局，复杂内容可能变化。WPS 也提供 PDF 编辑工具。因此 PDF 不是技术上绝对不可修改；这里的只读是遵循你的模块范围决定，不自动做 PDF→Word。<Link href={sources.pdf}>Word 的 PDF 转换说明</Link> · <Link href={sources.wpsPdf}>WPS PDF 产品说明</Link></p><p>WPS 的官方 WebOffice 文档明确区分文字、表格、演示、PDF 的预览与编辑能力。这证明要按类型判断，却不能证明这些在线能力已能离线嵌入本项目。<Link href={sources.wps}>WPS 预览与编辑格式表</Link></p></section>
    <section className="review-section"><h2>逐格式判断</h2><div className="audit-table"><table><thead><tr><th>格式</th><th>打开与查看</th><th>编辑目标</th><th>原格式边界</th></tr></thead><tbody>{formats.map(row=><tr key={row.name}><td>{row.name}<small>{row.kind}</small></td><td>{row.open}</td><td>{row.edit}</td><td>{row.limit}</td></tr>)}</tbody></table></div></section>
    <section className="review-section"><h2>为什么现有导入工具不能直接承担</h2><p>项目的 document_io 使用 Mammoth 将 DOCX 转成基础 HTML；它的目标是语义结构，而非完整复制 Word 版式。旧 DOC/WPS 路径也可能只恢复文字或要求转换器。把这个结果放进现在的编辑器，再用 docx 库导出，会重新构建文件，不能宣称原格式无损编辑。<Link href={sources.mammoth}>Mammoth 官方说明</Link></p><p>同样，“某个 Office 引擎支持打开 DOC”不等于它能原格式写回 DOC。ONLYOFFICE 官方把原生编辑和转换后编辑分列；转换路径必须在产品里明确显示，不能隐藏在打开按钮背后。<Link href={sources.onlyoffice}>编辑与转换能力的区分</Link></p></section>
    <section className="review-section"><h2>统一外壳，分离文档内核</h2><div className="model-diagram"><div className="model-root"><FileCheck2 size={20}/><strong>文件会话与能力判断</strong><span>不是扩展名白名单</span></div><div className="model-branches"><div><h3>文字、表格、演示</h3><p>分别维护原有模型、编辑操作和原格式读写。</p><small>首期包含三类完整编辑。公式不变成文字，动画不变成截图。</small></div><div><h3>原生笔记、源码与固定版式</h3><p>易辰原生笔记保留活页与语义；TXT/MD 保留源码；PDF 保持只读。</p><small>共用导航和保存反馈，不共用不适合的内容结构。</small></div></div></div><p>打开后的能力结果至少包含：可查看、可编辑、可写回原格式、保真范围和只读原因。文件内容、密码/保护状态、实际引擎、权限与是否有安全写回路径共同决定能力。</p></section>
    <section className="review-section"><h2>只读必须是执行规则</h2><div className="audit-table"><table><thead><tr><th>情况</th><th>界面</th><th>执行边界</th></tr></thead><tbody><tr><td>PDF 或仅支持查看</td><td>编辑工具全部灰色；保留翻页、搜索、缩放。</td><td>正文、粘贴、拖放、右键修改、画笔、表单与快捷键均不能写入。</td></tr><tr><td>TXT / MD 部分编辑</td><td>允许源码操作；不支持的富文本命令单独灰掉。</td><td>不能把不可保存的图片、字体或易辰语义偷偷写入原格式。</td></tr><tr><td>转换后可编辑</td><td>单独进入“转换副本”，明确目标格式。</td><td>不覆盖原文件。转换产生的损失必须可见。</td></tr><tr><td>加密、损坏、引擎缺失</td><td>给出具体原因和恢复入口。</td><td>无法可靠显示时就报不支持，不拿残缺文字冒充成功打开。</td></tr></tbody></table></div></section>
    <EngineRoutes/>
    <ProjectFit/>
    <section className="review-section"><h2>首期验收边界</h2><div className="audit-stage"><h3>本机服务已获设计层面认可，不在本轮安装</h3><p>首期包含电子表格和演示稿完整编辑。用户接受由易辰管理本机 Office 服务，但本轮只验证能否用于项目、准备接入方案，不安装服务，不把 HTML 做成脱离实际项目的正式系统。当前外壳继续用于快速审查。</p></div><div className="audit-stage"><h3>用真实文件证明读写，不只展示按钮</h3><p>文字验收中文字体、复杂分页、批注与修订；表格验收公式重算、多表引用、图表和格式；演示验收母版、备注、动画和嵌入媒体。分别建立打开、修改、另存、在原软件重开后的差异报告。完整编辑不等于未经验证地承诺 100% 支持所有 Office 特性。</p></div><div className="audit-stage"><h3>原文件保存与原生笔记保存分开</h3><p>外部原文件保留为权威来源；写回须检测其他程序修改，采用安全替换与失败恢复。导入为易辰副本是另一个明确动作。宏和外部链接默认不执行、不联网；本机文件不会自动上传到在线 Office 服务。语义和活页属于易辰原生格式，不假设它们能直接无损写入 XLSX 或 PPTX。</p></div></section>
    <section className="review-section sources-section"><h2>依据与尚未证明的事</h2><ul className="audit-sources"><li><Link href={sources.office}>Microsoft Office 文件格式参考</Link>：分别列出文字、工作簿和演示格式，并区分 Works 的 WPS 后缀。</li><li><Link href={sources.wps}>WPS WebOffice 格式表</Link>：金山格式与各类在线预览/编辑能力。不是本地嵌入授权或实测保真证明。</li><li><Link href={sources.pdf}>微软 PDF 转换说明</Link>、<Link href={sources.wpsPdf}>WPS PDF 官方页面</Link>：PDF 编辑/转换与原版查看不是一回事。</li><li><Link href={sources.encoding}>微软文本编码说明</Link>、<Link href={sources.markdown}>CommonMark 规范</Link>：TXT 编码与 Markdown 语法要单独处理。</li><li><Link href={sources.mammoth}>Mammoth</Link>、<Link href={sources.onlyoffice}>ONLYOFFICE 格式说明</Link>：结构转换不等于原格式往返。</li></ul><p>本次是官方资料与本地接口审查，没有用真实 DOC/XLSX/PPTX 样本证明某个候选引擎的完整兼容性，也没有安装引擎、启用云服务或修改生产模块。</p></section>
  </article>;
}

function EngineRoutes(){
  return <section className="review-section"><h2>两个真实编辑引擎候选</h2><div className="audit-table"><table><thead><tr><th>候选</th><th>为什么考察它</th><th>必须正视的条件</th></tr></thead><tbody>
    <tr><td>ONLYOFFICE Docs<small>优先做接入验证</small></td><td>包含文字、表格、演示三个编辑器；具备公式、透视表、母版和动画等真实编辑能力。DOCX / XLSX / PPTX 为主要原生输出。</td><td>需要本机 DocumentServer 和文件/保存回调服务，不是纯 JS 库。Community 为 AGPLv3；Developer 面向集成商、采用专有许可。移动网页编辑、自动化和品牌定制存在版本差异，不能默认全部免费可嵌入。</td></tr>
    <tr><td>Collabora Online<small>备选及对照</small></td><td>Writer / Calc / Impress 路线，使用 WOPI 对接宿主存储；覆盖微软及 ODF 文档。原格式保存能力仍须按实例与样本确认。</td><td>同样需要本机服务。CODE 是开发评估版本，不作为生产承诺；源码许可、发行二进制与商业支持条款应分别核对。</td></tr>
  </tbody></table></div><p><Link href={sources.engine}>ONLYOFFICE 功能与版本表</Link> · <Link href={sources.saving}>保存回调与格式限制</Link> · <Link href={sources.collabora}>Collabora 官方 SDK 手册</Link> · <Link href={sources.collaboraLicense}>许可条款</Link></p><p>这是接入可行性优先级，不是实测兼容性排名。没有安装或运行这两个引擎；安装体积、冷启动、离线运行、中文字体与不同平台表现均未验收。集成和分发许可需在选定版本后确认，此处不作法律结论。</p>
    <div className="audit-stage"><h3>不能把这套 HTML 功能区直接承诺给所有引擎</h3><p>统一的是文件会话、导航、只读状态和保存反馈。Office 引擎自己的命令体系和编辑表面不能靠换一个 iframe 就自动接上当前按钮。先保留其成熟编辑界面，逐项验证可用 API；没有对应能力的共享命令必须禁用，不制造“点了没有用”的工具栏。</p><p>Canvas Editor 也不是已定案的长期底座。成熟 Office 引擎能否同时承载易辰原生正文，必须另验行内语义、活页、拓印和未知对象保留，不能只因能编辑 DOCX 就认定这些扩展天然成立。</p></div>
    <div className="audit-stage"><h3>保存完成由宿主落盘确认</h3><p>编辑服务接收了修改，不等于原文件已经安全保存。宿主需要处理回调、会话与版本匹配、失败重试、外部修改冲突和恢复副本。关掉视图不能中断尚未完成的保存，也不能把个人工作区变成可任意访问的本机文件服务器。</p></div>
  </section>;
}

function ProjectFit(){
  return <section className="review-section"><h2>与易辰宿主的契合检查</h2><p><strong>结论：架构上有可接入路径，但尚不能宣布已兼容或已具备可靠回存。</strong>本轮只读核查了宿主源码，没有更改生产配置、注册模块、安装或启动 Office 服务。</p><div className="audit-table"><table><thead><tr><th>边界</th><th>已有能力</th><th>接入前的实际缺口</th></tr></thead><tbody>
    <tr><td>显示与隔离</td><td>Tauri 已允许 127.0.0.1 iframe；北辰设置页有受限 sandbox 与精确 source/origin 消息校验范例。</td><td>主页面并未任意放行本机脚本/API。优先验证 loopback 包装页；仍须测试编辑器的嵌入响应头、WebSocket、下载和权限。</td></tr>
    <tr><td>模块生命周期</td><td>已有 module 所有权、module_controlled 关闭规则和受监管侧车机制。</td><td>现有侧车要求易辰专有 stdio/认证/health 协议，不能直接塞入任意 Office 服务。需要专用适配与正式退出、保存排空策略。</td></tr>
    <tr><td>文件权限与保存</td><td>不透明 FileReference、受控文件选择、事务式另存，以及带 expected_revision 的本地文件 transfer 覆盖合同。</td><td>普通写接口上限 1 MiB，picker 另存上限 32 MiB，不能充当任意 Office 大文件保存通道。需要受限文件 URL 和 callback/WOPI 桥接到正确的存储领域。</td></tr>
    <tr><td>安全与异常恢复</td><td>已有身份与 generation 隔离、冲突检测、staging 和效果不确定状态。</td><td>Office 回调认证、去重、过期会话、迟到写回、崩溃恢复尚未接入。只授权本次文件，不开放任意路径、不把模块管理权限暴露给远端。</td></tr>
  </tbody></table></div><p>源码依据：<code>tauri.conf.json</code>、<code>beichen-settings-runtime.ts</code>、<code>runtime-lifecycle-registry.ts</code>、<code>yichen-managed-sidecar</code>、<code>system_file_picker</code>、<code>yichen-local-files</code>。详细路径、行号与后续验收准备保存在本目录的 <code>OFFICE_ENGINE_READINESS.txt</code>。</p><div className="audit-note"><AlertCircle size={20}/><span>Web 只是可替换的验证外壳。正式接入必须服从易辰的模块、存储和权限合同；不能反过来迁就这个 HTML 的临时 IndexedDB 或 Canvas Editor 快照模型。</span></div></section>;
}
