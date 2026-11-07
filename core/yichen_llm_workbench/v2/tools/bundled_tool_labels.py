"""Workbench display metadata for its bundled, host-bound tool packages."""

from __future__ import annotations


BUNDLED_TOOL_LABELS: dict[tuple[str, str], tuple[str, str]] = {
    ("browser.service", "browser_service.acquire"): (
        "获取浏览器会话", "获取由服务管理的浏览器会话，用于有界阅读、视觉核验或执行托管流程。"),
    ("browser.service", "browser_service.open"): (
        "打开网页", "在已获取的浏览器会话中打开 HTTP 或 HTTPS 网页，不反复强制切换前台。"),
    ("browser.service", "browser_service.observe"): (
        "读取网页内容", "读取限定范围的可见文字或语义内容，并保存为与当前网页绑定的产物。"),
    ("browser.service", "browser_service.find"): (
        "查找网页元素", "在当前网页版本中查找限定数量的语义元素引用。"),
    ("browser.service", "browser_service.act"): (
        "操作网页", "在受管网页中执行一次有界语义操作，或使用与截图绑定的图像坐标回退操作。"),
    ("browser.service", "browser_service.capture"): (
        "截取网页视口", "截取当前渲染视口，返回网页版本、视觉状态、像素尺寸及标准产物回执。"),
    ("browser.service", "browser_service.release"): (
        "释放浏览器会话", "释放浏览器会话并关闭其剩余网页，返回清理回执。"),
    ("browser.service", "browser_service.status"): (
        "读取浏览器状态", "读取指定浏览器会话的当前网页与操作终态。"),
    ("browser.service", "browser_service.cancel"): (
        "取消浏览器操作", "请求取消正在执行或近期保留的浏览器操作，并返回已记录的状态。"),
    ("browser.service", "browser_service.reconcile"): (
        "核对浏览器操作结果", "核对近期关联的浏览器操作在本地保留的最终状态。"),
    ("browser.service", "browser_service.navigate"): (
        "跳转网页", "将现有受管网页导航到一个通过策略检查的 HTTP 或 HTTPS 地址。"),
    ("browser.service", "browser_service.refresh"): (
        "刷新网页", "刷新一个受管网页并返回其新的网页版本状态。"),
    ("browser.service", "browser_service.wait"): (
        "等待网页状态", "在限定时间内等待一个已支持的网页或元素条件。"),
    ("browser.service", "browser_service.close"): (
        "关闭网页", "幂等关闭一个网页，保留浏览器会话供其他网页继续使用。"),
    ("browser.service", "browser_service.dom_source_fragment"): (
        "读取网页结构", "读取经过清理的当前 DOM 完整快照，限制字节数并附带精确的产物来源。"),
    ("browser.service", "browser_service.extract"): (
        "提取网页数据", "按引用执行宿主管理的声明式流程，使用有界且经过类型校验的参数。"),
    ("resource_index.structure", "resource.structure.read_directory"): (
        "读取资源目录", "读取资源相对目录下的有界条目视图；条目省略时仍返回完整的后缀统计。"),
    ("resource_index.structure", "resource.structure.read_directory_full_page"): (
        "分页读取完整资源目录", "按固定分页读取资源相对目录下的完整直接子条目。"),
    ("resource_index.structure", "resource.structure.complete_structure"): (
        "提交资源结构", "为当前绑定的资源任务封存一组最小可用的资源相对路径候选。"),
}
