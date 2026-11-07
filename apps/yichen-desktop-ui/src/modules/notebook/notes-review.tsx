import React from 'react';
import { AlertCircle } from 'lucide-react';

const Link=({href,children}:{href:string;children:React.ReactNode})=><a href={href} target="_blank" rel="noreferrer">{children}</a>;
const rows=[
  ['DOCX / Word 批注','正文范围和批注内容通过 ID 关联；作者、时间、回复、解决状态并不等于一段普通正文。','可由支持这些部件的引擎读取。需要分别验证经典和现代批注、重叠范围、回复与解决状态；不能只提取 comments.xml 的文字。'],
  ['XLSX / Excel','旧式 Notes（备注）与线程式 Comments（批注）是两种内容；以工作表和单元格为位置，插行后位置应更新。','必须同时读取。保留作者、回复和状态，还要检查旧备注的富文本、图片、大小与显示方式，不能悄悄把它们都改成普通评论。'],
  ['PPTX / PowerPoint','批注可以针对幻灯片、对象或文本；演讲者备注属于单张幻灯片的独立 Notes 内容。','批注与演讲者备注分开呈现。文本范围、对象 ID、线程、备注格式以及备注页不能互相冒充。'],
  ['WPS 保存的 DOCX / XLSX / PPTX','沿用相应容器，但实际写出的扩展、线程和属性取决于 WPS 版本与文件。','WPS 本身提供批注对象接口；这不是其他引擎往返保真的证明。必须用 WPS 实际生成的样本验证。'],
  ['DOC / XLS / PPT / WPS / ET / DPS','旧式或厂商格式；同一扩展名也可能对应不同的内部格式。','依赖专门解析器或原生引擎。转换后只能先另存副本，不能用新格式的支持结论代替旧格式验收。'],
  ['PDF','原生批注有页面坐标、文字四边形、作者和回复等；已压平为页面内容的标记不再是可枚举批注。','可以读取仍存在的原生批注。本模块按当前范围只读，不能添加、回复、解决或删除 PDF 批注；不能靠 OCR 猜测压平前的作者和线程。'],
  ['TXT / MD','TXT 没有统一的原生批注格式；MD 的 HTML 注释或方言标记不等于 Office 的范围批注。','保留原文；易辰附加注释需要独立旁车存储与稳定定位合同。此轮不往原文本注入私有标记。'],
];

export function NotesReview(){
  return <article className="review-surface" aria-label="批注与备注兼容审查">
    <header className="review-heading"><h1>记录可读，位置可追溯</h1><p>日志记下过程，评论讨论当前内容，定位注释补充具体文字。它们不应被页面行号绑住，也不能在文件转换时静默丢失。</p><div className="review-meta"><span>2026-10-23</span><span>原生原型已接入</span><span>Office 往返尚未实测</span></div></header>
    <section className="review-section"><div className="audit-note"><AlertCircle size={20}/><span>目前 HTML 可保存本版日志、评论和定位注释，但仍不能打开 Office 文件。下面区分格式本身、候选引擎和易辰实际接入，未把官方能力声明当作本机验证结果。</span></div></section>
    <section className="review-section"><h2>这次界面的归属</h2><p>删除顶端品牌栏。文档库管理新建、打开、保存、导出和文档属性；顶部功能区保留文档属性入口，页面、对象、结构不再占用右侧。左边只导航本文，右边只放日志与批注。左右窗格及功能区可收放；自动整页与适合宽度只改变显示比例，不改变物理纸张或文档内容。</p></section>
    <section className="review-section"><h2>文字锚点的合同</h2><div className="architecture-list">
      <div><strong>与正文一起移动</strong><p>注释 ID 附着在文字元素上，记录另存正文流 ID 与原始摘录。换行、分页、字体和纸张调整不改变身份；摘录只供辨认，不参与模糊定位。</p></div>
      <div><strong>失效不冒充成功</strong><p>文字全部删除后保留注释，明确标记原文位置失效。重复或分裂的锚点不选择第一个匹配。复制文字不会把原注释偷偷绑定到副本。</p></div>
      <div><strong>同一事务，同一份存档</strong><p>建立文字锚点与保存注释是一次文档修改，可以撤销和重做。完整快照保留记录；重开副本同步重映射文档、活页与注释的身份。</p></div>
      <div><strong>有边界的原型</strong><p>当前为本机纯文本记录，不伪造多人身份或 Office 回复线程。正文与单个单元格可绑定；跨单元格、页眉页脚及对象内部文字不冒充支持。正文已改变的待提交选区要求重新绑定，保留草稿。</p></div>
    </div><p>本轮不改变语义块输出，不规定 LLM 怎样替换或追加注释。完整属性读取接口可以看到记录及锚点；解释规则继续留在上层。</p><p>标准导出目前只输出文档页面，不输出这套新记录。DOCX / PDF / TXT 导出前明确提示，完整测试快照才是保留全部记录的备份。保存内容模板不携带私人日志、评论或注释绑定。</p></section>
    <section className="review-section"><h2>逐格式审查</h2><div className="audit-table"><table><thead><tr><th>来源</th><th>实际对象</th><th>读取与保留条件</th></tr></thead><tbody>{rows.map(([format,kind,contract])=><tr key={format}><td>{format}</td><td>{kind}</td><td>{contract}</td></tr>)}</tbody></table></div></section>
    <section className="review-section"><h2>现有工具与候选引擎</h2>
      <div className="audit-stage"><h3>现有 Mammoth 路径不能承担定位批注</h3><p>本项目普通 DOCX 转 HTML 路径没有显式启用批注引用样式。Mammoth 默认忽略批注，即使启用，也主要生成文末批注和链接；这不保留 Word 的完整范围、回复和解决状态。不能把基础 HTML 转换包装成批注无损导入。<Link href="https://github.com/mwilliamson/mammoth.js#comments">Mammoth 官方说明</Link></p></div>
      <div className="audit-stage"><h3>ONLYOFFICE 可作为候选，但自定义侧栏有额外条件</h3><p>官方提供现有批注读取、回复、定位和变更事件示例。不过示例使用的 Automation API connector 仅面向 Docs Developer，属于额外付费能力。引擎自带批注功能不能等同于免费实现易辰侧栏双向同步。<Link href="https://api.onlyoffice.com/docs/docs-api/samples/automation-api/working-with-comments">外部批注界面与 connector 条件</Link></p><p>其表格编辑器会把仅有旧式批注的文件转换为线程式批注，并在保存中同时写两种表示。这是兼容转换，不是旧备注对象原样保留的保证。<Link href="https://api.onlyoffice.com/docs/docs-api/get-started/how-it-works/commenting">表格批注转换规则</Link></p></div>
      <div className="audit-stage"><h3>Collabora 和 WPS 仍需逐类证据</h3><p>Collabora 提供评论、回复和解决等操作；WPS 有自己的批注集合 API。这些证明存在接入能力，不证明我们已获得离线授权、统一侧栏接口或完整往返保真。优先保留候选引擎原生审阅界面，再核查允许调用的接口。<Link href="https://help.collaboraoffice.com/24.04/en-US/text/shared/menu/comment_menu.html?DbPAR=WRITER">Collabora 评论菜单</Link> · <Link href="https://open.wps.cn/documents/app-integration-dev/wps365/client/wpsoffice/jsapi/wps/Comments/obj">WPS Comments API</Link></p></div>
    </section>
    <section className="review-section"><h2>接入前必须通过的样本门槛</h2><ol className="audit-sources"><li>Word 和 WPS 各生成经典与现代批注样本：重复原文、重叠选区、跨段落、回复、已解决、中文作者与时区。按内容、定位、作者、时间、线程、状态分别核对。</li><li>Excel 同时放旧备注和线程批注，再执行插行、改名、移动工作表。检查单元格锚点、备注图片和富文本，不用正文评论模拟。</li><li>PowerPoint 同时放文本/对象批注与演讲者备注。移动对象、重排幻灯片后检查定位与 Notes 页，分别验收。</li><li>PDF 使用原生批注和压平标记两组样本；只读时可查看、搜索和定位，但所有写入入口都拒绝操作。</li><li>每组走完打开、修改、保存、关闭、重新打开，再由 Office/WPS 检查。覆盖未知扩展保留、外部文件冲突、服务异常和迟到回调。</li><li>没有安全回存路径或发现丢失时降为只读或明确另存转换副本，禁止以“打开成功”掩盖批注丢失。</li></ol></section>
    <section className="review-section sources-section"><h2>格式依据</h2><ul className="audit-sources">
      <li><Link href="https://learn.microsoft.com/en-us/office/open-xml/word/how-to-insert-a-comment-into-a-word-processing-document">Word 范围与批注部件</Link>；<Link href="https://learn.microsoft.com/en-us/dotnet/api/documentformat.openxml.office2013.word.commentex?view=openxml-3.0.1">回复父项与解决状态扩展</Link>。</li>
      <li><Link href="https://support.microsoft.com/en-us/excel/the-difference-between-threaded-comments-and-notes">Excel 的 Comments 与 Notes</Link>；<Link href="https://learn.microsoft.com/en-us/openspecs/office_standards/ms-xlsx/adb84732-9fc8-48b6-bddc-6b0bcdaad940">线程批注结构</Link>。</li>
      <li><Link href="https://support.microsoft.com/en-us/powerpoint/modern-comments-in-powerpoint">PowerPoint 现代批注</Link>；<Link href="https://support.microsoft.com/en-US/PowerPoint/training/add-speaker-notes-to-your-slides">独立的演讲者备注</Link>。</li>
      <li><Link href="https://developer.adobe.com/acrobat-pdfl-sdk/guides/jsapiref/annotation-apis">PDF 原生批注 API 与属性</Link>。</li>
    </ul><p>当前结论来自官方资料、本地导入路径与适配器源码检查。没有安装 Office 服务，没有对真实 Office/WPS 文件宣称通过往返验收。</p></section>
  </article>;
}
