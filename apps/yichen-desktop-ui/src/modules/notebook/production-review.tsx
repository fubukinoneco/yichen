import React from 'react';
import { AlertCircle, FileText } from 'lucide-react';
import type { DocumentCapabilities } from '../../tools/document-capabilities/index.js';
import type { NotebookDocument } from '../../tools/document-core/contracts.js';

export function ProductionReview({ document, sourceLabel, capabilities, saveLabel }: { document: NotebookDocument | null; sourceLabel: string; capabilities: DocumentCapabilities | null; saveLabel: string }) {
  const actual = [
    ['阅读', capabilities?.actions.read], ['编辑', capabilities?.actions.edit], ['保存', capabilities?.actions.save],
    ['快捷编写', capabilities?.actions.quick], ['原生对象', capabilities?.actions.nativeObjects], ['纸张操作', capabilities?.actions.pageOperations],
  ] as const;
  return <article className="review-surface" aria-label="生产能力审查">
    <header className="review-heading"><h1>笔记本能力审查</h1><p>{document?.title || '尚未选择文档'} · .ycnote v1 · {sourceLabel}</p></header>
    <section className="review-section"><h2>当前文档</h2><dl className="property-list"><dt>实际格式</dt><dd>{document ? '易辰原生文档 · .ycnote v1' : '未绑定'}</dd><dt>保存目标</dt><dd>{sourceLabel}</dd><dt>确认基线</dt><dd>{document ? `r${document.revision}` : '未绑定'}</dd><dt>当前状态</dt><dd>{saveLabel}</dd><dt>活页本</dt><dd>{document ? `${document.leaves.length} 本，引用不拥有本体` : '未绑定'}</dd></dl>
      <div className="audit-table"><table><thead><tr><th>能力</th><th>当前来源状态</th></tr></thead><tbody>{actual.map(([label, action]) => <tr key={label}><th scope="row">{label}</th><td>{!document ? '尚未绑定文档' : action ? action.enabled ? '可用' : `不可用 · ${action.reason}` : '原生文档库能力；实际写入仍由模块存储授权检查'}</td></tr>)}</tbody></table></div>
    </section>
    <section className="review-section"><h2>已接入的合同</h2><div className="audit-table"><table><thead><tr><th>区域</th><th>实现边界</th><th>尚不能等同于</th></tr></thead><tbody>
      <tr><td>标准页、画布与对象</td><td>共享标准编辑工具；保留语义构件、真实输入字段、手写源数据与未知载荷。</td><td>全部字体、复杂跨页表格与操作系统输入法均已人工验收。</td></tr>
      <tr><td>三种样式与完整页</td><td>同一控制器和文档会话，显示交接不重新打开来源；阅读投影的写 API 受权限门限制。</td><td>关闭视图会停止保存、模型任务或模块工作。</td></tr>
      <tr><td>原文件保存</td><td>受控来源会话，按格式和授权能力写回；版本冲突保留草稿。</td><td>提取文本工件可以覆盖原文件，或所有格式都可原位保存。</td></tr>
      <tr><td>导出副本</td><td>生成前显示逐对象、逐字段的转换或移除清单；桌面目标由标准文件选择端口授权。</td><td>原生对象会自动成为其他格式的可编辑对象，或导出会修改源文档。</td></tr>
      <tr><td>文档库</td><td>原生库和原文件/工件来源分开；原生导入明确创建独立副本。</td><td>已经实现最近原文件记录、任意路径打开或文档永久删除。</td></tr>
    </tbody></table></div></section>
    <section className="review-section"><h2>格式与验证状态</h2><div className="audit-table"><table><thead><tr><th>范围</th><th>当前声明</th></tr></thead><tbody>
      <tr><td>TXT / Markdown / HTML</td><td>编辑实际源文本，按来源编码与换行写回；格式特有能力以打开的会话为准。</td></tr>
      <tr><td>PDF 与电子书</td><td>标准阅读器提供页或章节导航；PDF 为产品只读，不伪造原位批注写入。</td></tr>
      <tr><td>Office 原生与交换</td><td>工作簿/演示使用独立 .ycoffice 模型和原文档库 owner；DOCX/XLSX/PPTX 受限交换需逐项确认损失。XLSX 仅真实已验证 scalar-cell profile 可按原权限写回；其他外部格式不假称可原处覆盖。</td></tr>
      <tr><td>旧二进制格式</td><td>继续按原读取能力或已认证受控服务处理，不把 DOC/XLS/PPT 改后缀当作新格式；无受测写回能力时只读。</td></tr>
      <tr><td>自动化协议夹具</td><td>用于证明权限、CAS、数据保留与交接合同，不代替真实 Office 服务、系统文件对话框或操作系统输入法验收。</td></tr>
      <tr><td>历史设计记录</td><td>另列 2026-10-23 原型基线；其中旧“本版”描述不是当前生产能力声明。</td></tr>
    </tbody></table></div><div className="audit-note"><AlertCircle size={18} /><span>缺少来源能力或专业引擎时，命令禁用并显示原因，不把读取成功冒称为可编辑或可原位保存。</span></div></section>
  </article>;
}
