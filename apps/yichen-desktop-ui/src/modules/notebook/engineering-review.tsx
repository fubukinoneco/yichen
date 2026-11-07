import { AlertCircle, ChevronDown, FileCode2 } from "lucide-react";

const requirements = [
  {
    id: "1",
    title: "先核对层级，再设计入口",
    result: "模组分发、模块业务、标准工具、组件实例和显示投影分别建模。",
    gap: "旧 notebook 手册是评审稿，不是已注册模块；正式身份与宿主接线仍待验证。",
    evidence:
      "YICHEN_V0_1_DESIGN_MANUAL.md:85；COMPONENT_AUTHORING_HANDBOOK.md:9-18,209。",
  },
  {
    id: "2",
    title: "编辑与阅读是共享工具",
    result:
      "工具负责编辑表面、命令、选区和读取；笔记本负责多文档、模板、活页与长期事实。",
    gap: "当前 Canvas Editor 是可替换的实验适配器，不代表新标准工具已登记、授权或接入。",
    evidence:
      "yichen-standard-tools/src/lib.rs:975；standard_text.rs:44；src/host-ports.ts:3。",
  },
  {
    id: "3",
    title: "沿用完整子页面与当前设计语言",
    result:
      "继续使用功能区、本文导航、属性与独立审查页，不另做落地页或模拟系统窗口。",
    gap: "页面可见不等于能力完成；编辑、只读、恢复与保存都需要真实链路证据。",
    evidence: "本轮用户第 3 项；yichen_window_view_standard.md:7,93。",
  },
  {
    id: "4",
    title: "规划合并为笔记本，不删除生产入口",
    result:
      "新笔记本是模块业务与多文档容器，不承袭 journal/wordbook 的组件实例额度。",
    gap: "本轮仅工程稿与 HTML。旧工具、组件、数据、任务及注册不删、不迁、不改。",
    evidence:
      "本轮用户第 4 项及后续范围纠正；WORKSPACE_PROJECTION_PRINCIPLES.md:19-25。",
  },
  {
    id: "5",
    title: "模板支持多页重复单元与真实分页",
    result:
      "自然输入按行自动增加空白续页；显式“新增下一页”才拓印完整 N 页模板单元，并从新物理页开始。",
    gap: "本轮新增真实物理页组拓印；固定层、填写层、正文区尚未完成。跨页表格与浮动对象的模板捕获明确拒绝，避免失真。",
    evidence: "本轮用户第 5 项；0.3:676-740；src/contracts.ts:53-65。",
  },
  {
    id: "6",
    title: "设计审查长期保留",
    result:
      "依据、纠正、能力状态与开放问题作为独立子页面保留，正式版也可查看。",
    gap: "当前是可嵌入审查组件；正式宿主入口与更新机制仍待集成验证。",
    evidence: "本轮用户第 6 项；ENGINEERING_DRAFT_20261023.md。",
  },
  {
    id: "7",
    title: "检查真实结构，重做语义构建",
    result:
      "实际对象 JSON、用户自然语言规则、稳定子元素引用与完整代换结果分别可见。",
    gap: "原版只有 labels/output，本轮有构件树、稳定引用及独立手写源数据；文档级统一框选、自由路径构件、页上笔迹与浮动仍未完成。",
    evidence: "用户归档:1144,2214-2215,3964,4122；src/objects.ts:4-15,95-145。",
  },
] as const;

const toolFacts = [
  [
    "文字编辑",
    "yichen.text_editor / compose",
    "前端编辑能力，不拥有笔记本文档库。",
  ],
  [
    "文档转换",
    "yichen.document_io / convert",
    "安全 HTML/文字转换和 warnings，不等于完整 Office 往返。",
  ],
  [
    "文件选择",
    "yichen.system_file_picker",
    "受控引用和目标，不开放任意本机路径。",
  ],
  [
    "当前日志组件",
    "yichen.journal",
    "正文 memory_until_export；与旧 PG journal 是不同来源。",
  ],
  [
    "条目单词本",
    "yichen.entry_wordbook",
    "字段与学习业务，不是分页引擎；旧校准/保存策略不能照搬。",
  ],
] as const;

const portMappings = [
  [
    "页面与编辑器",
    "模块子页面 + 标准编辑/阅读工具",
    "视图不是新实例；编辑库快照不是长期文件格式。",
  ],
  [
    "IndexedDB",
    "身份作用域的业务 repository",
    "文档隔离、revision 冲突、失败恢复。",
  ],
  [
    "浏览器选择与下载",
    "受控文件引用、picker 与安全写回",
    "取消不算成功，不以任意路径代替授权。",
  ],
  [
    "图像与输出",
    "受管资源、打印与导出端口",
    "主文档和活页分离；图像回退不替代原载荷。",
  ],
  [
    "完整快照",
    "精确 revision 的属性读取端口",
    "只读，不调用模型，不决定全局替换/追加。",
  ],
] as const;

const semanticExample = {
  exampleOnly: true,
  construction: {
    version: 1,
    nodes: [
      { nodeId: "a", kind: "text", text: "A" },
      { nodeId: "arrow", kind: "symbol", symbol: "→", definition: "推导" },
      { nodeId: "b", kind: "slot", text: "B" },
    ],
    rule: [
      { kind: "reference", nodeId: "a", field: "text" },
      { kind: "reference", nodeId: "arrow", field: "definition" },
      { kind: "reference", nodeId: "b", field: "text" },
    ],
  },
};

export function EngineeringReview() {
  return (
    <article className="review-surface" aria-label="笔记本工程稿审查">
      <header className="review-heading">
        <h1>笔记本与文本工具工程稿</h1>
        <p>
          先厘清真实模块边界，再验证多页模板、语义子元素和独立画布。这里记录本轮目标与现有差距，不把方案写成已经交付的能力。
        </p>
        <div className="review-meta">
          <span>2026-10-23</span>
          <span>工程稿与隔离 HTML</span>
          <span>生产代码不迁移、不删除</span>
        </div>
      </header>

      <section className="review-section">
        <div className="audit-note">
          <AlertCircle size={20} />
          <span>
            隔离 HTML 的行为验证与正式宿主验收分开记录。当前运行证据见
            VALIDATION.txt；源码审查和旧评审稿都不能替代用户裁决或生产接入验证。
          </span>
        </div>
      </section>

      <section className="review-section">
        <h2>七项要求与真实差距</h2>
        <div className="requirements">
          {requirements.map((item) => (
            <details className="requirement" key={item.id}>
              <summary>
                <span className="req-id">{item.id}</span>
                <span className="req-title">
                  {item.title}
                  <small>本轮工程校准</small>
                </span>
                <span className="capability-state state-部分实现">
                  隔离原型
                </span>
                <ChevronDown size={15} />
              </summary>
              <div className="req-body">
                <dl>
                  <dt>设计结论</dt>
                  <dd>{item.result}</dd>
                  <dt>真实差距</dt>
                  <dd className="limit">{item.gap}</dd>
                  <dt>依据</dt>
                  <dd>{item.evidence}</dd>
                </dl>
              </div>
            </details>
          ))}
        </div>
      </section>

      <section className="review-section">
        <h2>业务、工具与视图各有归属</h2>
        <div className="model-diagram">
          <div className="model-root">
            <FileCode2 size={20} />
            <strong>笔记本模块</strong>
            <span>多文档容器与持久业务</span>
          </div>
          <div className="model-branches">
            <div>
              <h3>共享编辑与阅读工具</h3>
              <p>连续内容、格式、选区、命令、对象表面与真实排版。</p>
              <small>不另外保存一份业务文档库。</small>
            </div>
            <div>
              <h3>宿主与文件服务</h3>
              <p>身份、授权、资源、窗口、完整页、文件 I/O 和任务生命周期。</p>
              <small>关闭显示不等于停止模块与已接受作业。</small>
            </div>
          </div>
          <div className="model-bottom">
            <span>模组负责发现与分发</span>
            <span>文档不是窗口或组件实例</span>
            <span>正式注册身份仍待接入确认</span>
          </div>
        </div>
        <p>
          按模块入口规划笔记本，不代表可以删除所有名字里带“文本”的工具。正式
          ID、系统核心可移除边界与菜单位置分别处理，不能用改名代替业务迁移。
        </p>
      </section>

      <section className="review-section">
        <h2>旧代码提供什么</h2>
        <div className="audit-table">
          <table>
            <thead>
              <tr>
                <th>层次</th>
                <th>真实入口</th>
                <th>边界</th>
              </tr>
            </thead>
            <tbody>
              {toolFacts.map(([name, entry, limit]) => (
                <tr key={entry}>
                  <td>{name}</td>
                  <td>
                    <code>{entry}</code>
                  </td>
                  <td>{limit}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        <p>
          后续迁移须分别识别当前内存日志、旧 PostgreSQL
          日志和单词本。先只读扫描、预览映射与损失，再写新事实，经用户验收后另行决定旧入口退役。本轮不执行这些动作。
        </p>
        <details className="requirement">
          <summary>
            <span className="req-title">源码定位与不可照搬的行为</span>
            <ChevronDown size={15} />
          </summary>
          <div className="req-body">
            <dl>
              <dt>编辑工具</dt>
              <dd>
                <code>yichen-standard-tools/src/lib.rs:975</code>；
                <code>standard_text.rs:44</code>。调用通过实际授权
                facade，不导入另一组件或聚合注册表。
              </dd>
              <dt>日志来源</dt>
              <dd>
                <code>yichen.journal/component.json:232</code> 与{" "}
                <code>yichen-journal/src/lib.rs:14,168</code>。组件临时正文和 PG
                条目不是同一数据。
              </dd>
              <dt>单词本</dt>
              <dd>
                <code>entry_wordbook/frontend/model.ts:476</code>{" "}
                的最新模板校准、<code>controller.ts:257</code>{" "}
                的分文件保存不能成为新文档的无损与 CAS 合同。
              </dd>
              <dt>真实存储</dt>
              <dd>
                <code>component_user_data.rs:35,170,447</code>：person/component
                数据根、单文件 240 KiB
                与实例授权检查，不能误称每实例一个独立库。
              </dd>
            </dl>
          </div>
        </details>
      </section>

      <section className="review-section">
        <h2>模板是一个或多个真实页的重复单元</h2>
        <p>
          空白模板与两页模板都来自同一机制。自然输入按真实行排版自动增加空白续页，不自动复制模板。显式“新增下一页”才拓印完整
          N 页单元，并通过真实分页从新物理页开始，不接着上一页剩余空间。
        </p>
        <div className="audit-note">
          <AlertCircle size={20} />
          <span>
            这两条增长路径已有用户最新裁决。仍未决定的是固定底稿碰撞与局部续接，不能用裁切、缩字或覆盖掩盖。
          </span>
        </div>
        <p>
          纸张区域右上角保留“新增下一页”主按钮，功能区收起后仍可操作。当前页组可保存、拓印并从真实新页追加；旧内容模板明确标识，不猜测转换。固定层、独立填写层和正文区域尚未实现；跨页表格及浮动对象暂不能固化为页组。
        </p>
      </section>

      <section className="review-section">
        <h2>独立无限画布，不与物理页混排</h2>
        <p>
          用户最新明确：每个内容表面只能是标准页或官方独立画布，不能把画布塞入物理排版，也不能把
          A4
          高度改成无限。活页本独立选择空白标准页、画布或适用模板，不必与引用来源同类型；两类表面可以互相引用，不混用分页事实。
        </p>
        <p>
          标准正文与标准活页本分别维护自己的连续流；一本可有多张物理页，活页本不计主页码。画布按对象范围向右下扩展，这仍是有界渲染实验，不是无限虚拟化或完整思维导图引擎。画布的物理打印转换尚未开放，不静默切割原画布。
        </p>
      </section>

      <section className="review-section">
        <h2>活页本承载注释，引用不拥有本体</h2>
        <p>
          注释直接写在可编辑活页本中，不再并列创建另一套注释正文。同一本可被标准页或画布的多个位置引用，活页本之间也可相互引用。所有本体在左侧平铺，没有固有父子层级；打开一本直接进入内容，不为它生成目录树。
        </p>
        <p>
          文字位置绑定实际文字的稳定标记，画布位置绑定节点或文字范围，不依靠行号或相同引文猜位置。每本单独保存多条引用位置；引用全部移除仍保留本体。只有左侧明确删除本体才移除该本和本内日志、评论，其他活页本不级联删除，统一历史可撤销。
        </p>
        <p>
          旧测试快照中的纯文本注释保留原样，只有显式转换时才把原文、引文与时间转入活页本，并在同一事务移除旧记录。完整
          JSON 与自然语言检查按独立表面列出引用属性，不递归展开，不借此新增 LLM
          追加策略。跨文档共享与正式宿主权限尚未实现。
        </p>
      </section>

      <section className="review-section">
        <h2>语义块必须有真正的内容树</h2>
        <div className="audit-table">
          <table>
            <thead>
              <tr>
                <th>部分</th>
                <th>应有事实</th>
                <th>当前实验与缺口</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>视觉构件</td>
                <td>
                  稳定 ID 的文字、槽位、符号、线条、图片、子块和局部层级。
                </td>
                <td>
                  已替换为可编辑构件树；原图、文字样式和表格保留。折线逐点编辑及自由手绘尚未完成。
                </td>
              </tr>
              <tr>
                <td>用户输出</td>
                <td>
                  明确的固定输出，或 literal/reference
                  规则；嵌套引用可确定计算。
                </td>
                <td>
                  稳定引用与递归代换已接入；缺引用阻止保存。已知构建版本的结果与回退不一致时拒绝载入。
                </td>
              </tr>
              <tr>
                <td>合并与恢复</td>
                <td>原子元素实际重父化；初始输出机械换行，一次事务可撤销。</td>
                <td>
                  源元素成为实际子内容；局部多选、框选、组合与缩放可操作。尚未替换整个文档的统一跨对象选择系统。
                </td>
              </tr>
              <tr>
                <td>排版</td>
                <td>
                  行内是真正文字原子；外接框占位；宽度来自当前栏或单元格。
                </td>
                <td>
                  整页正文宽不足以证明窄表格与缩进约束，局部层级也不等于文档级浮动。
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <p>
          构建载荷单独版本化，旧对象仅在用户主动编辑确认后升级，未知版本原样保留。缺失引用、循环或超预算必须报错；不执行脚本，不让模型猜图代替用户定义。
        </p>
        <details className="requirement">
          <summary>
            <span className="req-title">候选规则示例：A → B</span>
            <ChevronDown size={15} />
          </summary>
          <div className="req-body">
            <p>
              以下仅是设计夹具，不是读取了当前文档。用户给箭头定义“推导”，规则显式引用三个节点，结果是{" "}
              <strong>A推导B</strong>；将 B 改成 C 后为 <strong>A推导C</strong>
              。外层增加“定义：”得到“定义：A推导C”。
            </p>
            <pre className="snapshot">
              {JSON.stringify(semanticExample, null, 2)}
            </pre>
          </div>
        </details>
      </section>

      <section className="review-section">
        <h2>图片只是回退，内部内容仍可编辑</h2>
        <p>
          单击选中整个语义块或手写图；双击按实际图框内坐标选择最近的可编辑输入框，不打开已知模块对象的图片预览。输入框在回退图形上有底线，保存修改真实文字槽、源文字或子块，重新生成同一份输出与
          PNG 回退。异步保存前再次核验原对象，拒绝用过期位置覆盖新内容。
        </p>
        <p>
          手写图单独保存笔迹、颜色、宽度与文字槽，文字不是识别结果。旧版纯位图不能还原原笔迹，只在用户主动编辑时作为保留底图；新笔迹和文字槽仍可继续编辑。普通图片与未知模块保持原有行为，不伪造输入框。只读模式不进入内部编辑。
        </p>
      </section>

      <section className="review-section">
        <h2>真实 JSON 与派生自然语言分开检查</h2>
        <p>
          实际检查入口应读取同一 revision
          的完整事实，分别展示对象载荷、用户源规则、派生结果与回退。未保存草稿需单独标识。若预览截断，必须明确说明并提供完整原文，不能把示例结构冒充真实文档。
        </p>
        <p>
          局部输出检查不扩展为新的 LLM
          工作流。全局替换、追加、索引、提示构造与模型调用继续独立设计；读取属性本身不能修改正文或产生
          revision。
        </p>
      </section>

      <section className="review-section">
        <h2>Web 外壳到宿主端口</h2>
        <div className="audit-table">
          <table>
            <thead>
              <tr>
                <th>实验外壳</th>
                <th>正式映射方向</th>
                <th>验证边界</th>
              </tr>
            </thead>
            <tbody>
              {portMappings.map(([current, target, limit]) => (
                <tr key={current}>
                  <td>{current}</td>
                  <td>{target}</td>
                  <td>{limit}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        <p>
          <code>host-ports.ts</code> 是接入草图，不是已交付 facade。Office
          服务、文件回存、权限及视图 handoff
          都须对照真实宿主合同，不把临时浏览器状态搬成生产权威。
        </p>
      </section>

      <section className="review-section sources-section">
        <h2>证据与下一道门</h2>
        <p>
          完整路径、行号、层级审查、七项对应与迁移方案保存在同目录{" "}
          <code>ENGINEERING_DRAFT_20261023.md</code>
          。本页保留当前审查的简表与可展开细节，不替代实际 JSON 检查或运行结果。
        </p>
        <ul className="audit-sources">
          <li>
            用户原文：交接归档
            1144、2214-2215、3962-3964、4122；本轮七项要求及最新独立画布裁决。
          </li>
          <li>
            0.3 基线：透明与局部层级 284-336；构件与输出 458-612；拓印
            618-668；模板 676-740。
          </li>
          <li>
            验证目标：语义子元素编辑、嵌套输出联动、真实行内、两页模板、保存重开、模块回退与主/活页分离。
          </li>
        </ul>
        <p>
          真实系统输入法、正式宿主接入、Office
          往返保真和生产发行尚未由这份工程稿证明。
        </p>
      </section>
    </article>
  );
}
