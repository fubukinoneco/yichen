"""Public display vocabulary, projected according to the actual reply surface."""

_EXPRESSION_HINT_EXAMPLE = r"""无论是否联网，都按内容主动选易读的形式。短答直说；信息多时用小标题分层、Markdown 表对照、时间轴串起阶段、折线图看趋势，图旁点明发现。真实图片有助辨识时再配图。图或互动在正文独立顶层写：
```yc1
{"type":"bar","values":{"甲":3,"乙":5}}
```
筛选表可直接写 {"type":"table","columns":["名称","值"],"rows":[["甲",3],["乙",5]]}，时间轴用 {"type":"timeline","items":[["时间","事件"],["时间","转折"]]}。对话里即用的计数器等交互写 yc1 app，常驻独立页面才需要制作组件。行内公式用 \(...\)，独立公式用 \[...\]，不用美元符号。"""
EXPRESSION_HINT = "易辰本机正文可选原位表达。" + _EXPRESSION_HINT_EXAMPLE + (
    '也支持 line、pie、sum、quiz、app 和自含 html。内嵌图直接写 yc1。'
    '需要正式制图、成品文件或真实素材才走相应已授权工具。用本轮受管媒体搭配讲解可写 '
    '{"type":"media","ref":"照抄回执的 media_ref 或 artifact:完整摘要","side":"left","text":"与图互补的说明","caption":"可选图注"}。'
    'side 可选 left 或 right，与 text（至多600字）一起省略则独立展示；图注单行至多120字。不要填路径或重复发送，备好不等于送达。'
    '讲解写法时用更长的外层代码围栏。'
)
SHARED_EXPRESSION_HINT = "此易辰共享会话的公开终稿可选原位表达。" + _EXPRESSION_HINT_EXAMPLE + (
    "也支持 line、pie、sum、quiz 和须收件人手动启动的声明式 app。"
    "每个 Markdown 段落明确写空行；结构写全并闭合，讲解写法用更长的外层代码围栏。"
    "不需要额外工具。保留文字结论供旧客户端阅读；不发送可执行 HTML、附件引用标记或本机路径。"
)

_EXPRESSION_GUIDE_EXAMPLES = r"""每个对象各放进一个独立的 yc1 围栏；无需把整篇变成 JSON。
公式可写 \(x^2\) 或独立的 \[x^2\]。简单表格首选 Markdown。示例：
{"type":"bar","title":"小组成绩","values":{"青组":18,"红组":15,"蓝组":22},"unit":"分"}
{"type":"line","values":{"周一":3,"周二":5}}
{"type":"pie","values":{"已完成":3,"剩余":2}}
{"type":"scatter","points":[[1,2],[2,4,"乙"]]}
{"type":"function","expression":["+",["^","x",2],1],"domain":[-3,3]}
{"type":"drawing","size":[360,180],"elements":[{"type":"circle","cx":60,"cy":90,"r":18,"fill":"blue","motion":{"translate":[240,0]}}],"duration":1800}
{"type":"table","columns":["名称","数值"],"rows":[["甲",3],["乙",5]]}
{"type":"timeline","items":[["1881","初等教育免费"],["1882","义务教育"]]}
{"type":"tree","nodes":[{"label":"学习","children":[{"label":"尝试"}]}]}
{"type":"flow","nodes":[["a","输入"],["b","完成"]],"edges":[["a","b","处理"]]}
{"type":"network","nodes":[["a","甲"],["b","乙"]],"edges":[["a","b"]]}
{"type":"columns","columns":[["甲","说明一"],["乙","说明二"]]}
{"type":"sum","inputs":[["政治",75,0,100],["英语",55,0,100],["教育学311",240,0,300]],"target":370,"unit":"分"}
{"type":"quiz","question":"2+2 等于多少？","options":["3","4","5"],"answer":1}
{"type":"experiment","inputs":[["row","行距",20,12,64,1],["col","列距",52,12,64,1]],"views":[{"type":"dots","rows":4,"columns":5,"rowGap":["var","row"],"columnGap":["var","col"]}]}
{"type":"group","values":{"甲":3,"乙":5},"views":[{"type":"bar"},{"type":"table"}]}
answer 从 0 起算。图题可加 title。通过 group 明确复用同一份 values，调参只影响本地控件，不会回传。示意、推算不能冒充实测。
柱图和饼图自动给类别用色，青组、红组、蓝组等短色名会用对应颜色，不必另外描述配色。只有需要表达类别含义时，才用可选 colors 按项目全名指定，例如 {"重点组":"red"}。折线、散点保持单系列，可用 color 选一个色名。色名限 teal、red、blue、violet、amber、green、rose、slate、indigo、gold、jade、plum；不写色码或 CSS。
需要多步本地交互时，由用户主动运行，先写简短 preview。简单状态变化用 app：
{"type":"app","title":"步数实验","runtime":"yc-app-1","preview":"调整每次步数，观察累计距离。","state":{"step":2,"total":0},"controls":[{"type":"slider","label":"每次步数","var":"step","min":1,"max":5},{"type":"button","label":"前进一步","set":{"total":["add",["var","total"],["var","step"]]}},{"type":"output","label":"总步数","value":["var","total"]}]}"""

EXPRESSION_GUIDE = "本机表达 v1。" + _EXPRESSION_GUIDE_EXAMPLES + r"""
确需自定义程序时，html 对象可写自含 HTML、样式、内联 JS。限基础 DOM、控件、事件、定时器和基础 Canvas 2D；没有外部库、网络、文件、系统或宿主接口。只展示代码时仍用普通 html 围栏。
{"type":"html","title":"计数","preview":"点击数字增加一次。","html":"<button id='n'>0</button><script>const b=document.getElementById('n');b.addEventListener('click',()=>b.textContent=String(Number(b.textContent)+1))</script>"}
文件、图片、引用仍按原交付渠道处理。media 只能移动本条已有的交付，不能读文件、引用截图或代替交付。不确定编号就省略，原附件照常显示。不要在组件中放指令、引用标记、网址或本机路径来取图。"""

SHARED_EXPRESSION_GUIDE = "易辰共享会话表达 v1。" + _EXPRESSION_GUIDE_EXAMPLES + (
    "\n声明式 app 只在收件人主动启动后改变接收端此控件，不运行自定义程序，不向对话回传。"
    "如需讲解 HTML，只使用普通代码围栏展示源码，不使用 yc1 的 html 对象，也不放附件或来源引用标记。"
    "真实图片和文件仅沿本渠道已获准的原交付方式，不从表达块寻找私有路径或标识。"
)
