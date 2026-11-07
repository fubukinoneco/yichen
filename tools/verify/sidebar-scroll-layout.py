"""Exercise shell scroll ownership using actual styles, without screenshots."""

import os
from pathlib import Path

from playwright.sync_api import sync_playwright


ROOT = Path(__file__).resolve().parents[2]
UI = ROOT / "apps/yichen-desktop-ui/src"
CSS = "\n".join(
    (UI / path).read_text(encoding="utf-8")
    for path in (
        "design/tokens.css",
        "styles.css",
        "modules/planning/planning.css",
        "modules/planning/planning-sidebar.css",
        "components/resources/resource-manager-view.css",
    )
)
ROWS = "".join(
    f'<button type="button" {"data-entry-last" if index == 59 else ""}>Entry {index}</button>'
    for index in range(60)
)
SURFACES = {
    "module": '<section class="sidebar-surface"><header class="sidebar-heading"><h1>Modules</h1></header>'
    f'<div class="sidebar-list">{ROWS}</div><button class="sidebar-primary-command">Open</button></section>',
    "jobs": '<section class="system-job-status system-job-status--sidebar"><header class="system-job-status__header">Jobs</header>'
    f'<div class="system-job-status__compact-body">{ROWS}</div></section>',
    "planning": '<section class="planning-sidebar"><header class="planning-section-header">Planning</header>'
    f'<section class="planning-sidebar-section">{ROWS}</section></section>',
    "resource": '<section class="sidebar-surface resource-logic-sidebar"><header class="sidebar-heading">Resources</header>'
    '<div class="resource-logic-sidebar__search"><input><button>+</button><button>-</button></div>'
    f'<div class="resource-logic__tree">{ROWS}</div><small>Status</small><button>Open</button></section>',
    "unmanaged": f'<section><h1>New module</h1>{ROWS}</section>',
}


def run() -> None:
    with sync_playwright() as playwright:
        executable = os.environ.get("YICHEN_CHROMIUM_PATH")
        browser = playwright.chromium.launch(
            headless=True, **({"executable_path": executable} if executable else {})
        )
        page = browser.new_page()
        # WebView.setZoom changes the effective CSS viewport; 426 is 640 / 1.5.
        for width, height in ((1440, 900), (960, 640), (768, 512), (640, 426)):
            page.set_viewport_size({"width": width, "height": height})
            for name, surface in SURFACES.items():
                page.set_content(
                    '<div class="authenticated-shell"><div class="desktop-system"><div class="desktop-underlay">'
                    '<aside class="identity-workspace-rail"><section class="identity-card">Identity</section>'
                    '<section class="workspace-switcher"><header>Workspaces</header><div class="workspace-switcher-list">Workspace</div></section>'
                    '<nav class="system-toolbar"><div class="system-toolbar-group">'
                    + ROWS
                    + '</div><div class="system-toolbar-group system-toolbar-bottom"><button>Settings</button></div></nav>'
                    '<section class="system-sidebar">' + surface + '</section></aside>'
                    '<main class="desktop-work-area"><header class="desktop-status-bar">Status</header><div>Main area</div></main>'
                    '</div></div></div>'
                )
                page.add_style_tag(content=CSS)
                page.add_style_tag(content=".system-sidebar button {display:block;flex-shrink:0}")
                result = page.evaluate("""() => {
                  const root=document.querySelector('.system-sidebar');
                  const scrolls=[root,...root.querySelectorAll('*')].filter(node=>
                    ['auto','scroll'].includes(getComputedStyle(node).overflowY) && node.scrollHeight>node.clientHeight+1);
                  const rect=root.getBoundingClientRect();
                  const headings=['.identity-card','.workspace-switcher','.desktop-status-bar'].map(selector=>{
                    const box=document.querySelector(selector).getBoundingClientRect();return [box.top,box.bottom];
                  });
                  const tail=root.querySelector('[data-entry-last]');
                  tail.addEventListener('click',()=>tail.dataset.clicked='true');
                  tail.scrollIntoView({block:'center'});
                  const tailBox=tail.getBoundingClientRect();
                  const afterHeadings=['.identity-card','.workspace-switcher','.desktop-status-bar'].map(selector=>{
                    const box=document.querySelector(selector).getBoundingClientRect();return [box.top,box.bottom];
                  });
                  const toolbar=document.querySelector('.system-toolbar');
                  toolbar.scrollTop=toolbar.scrollHeight;
                  const toolTail=toolbar.querySelector('.system-toolbar-bottom').getBoundingClientRect();
                  const main=document.querySelector('.desktop-work-area').getBoundingClientRect();
                  const fixed=document.createElement('div');
                  fixed.style.cssText='position:fixed;left:20px;top:30px;width:1px;height:1px';
                  root.append(fixed);
                  const fixedBox=fixed.getBoundingClientRect();
                  return {scrolls:scrolls.map(node=>node.className),scrollTop:scrolls[0]?.scrollTop,
                    bottom:rect.bottom,top:rect.top,headings,afterHeadings,tail:[tailBox.top,tailBox.bottom],
                    fixed:[fixedBox.left,fixedBox.top],
                    toolbarTail:[toolTail.top,toolTail.bottom],main:[main.top,main.bottom],
                    outerHeight:document.documentElement.scrollHeight,viewport:innerHeight};
                }""")
                assert result["bottom"] <= height + 1, (height, name, result)
                assert len(result["scrolls"]) == 1, (height, name, result)
                assert result["outerHeight"] <= height + 1, (height, name, result)
                assert result["scrollTop"] > 0, (height, name, result)
                assert result["headings"] == result["afterHeadings"], (height, name, result)
                assert result["top"] <= result["tail"][0] < result["tail"][1] <= height + 1, (height, name, result)
                assert result["top"] <= result["toolbarTail"][0] < result["toolbarTail"][1] <= height + 1, (height, name, result)
                assert result["main"] == [0, height], (height, name, result)
                assert result["fixed"] == [20, 30], (height, name, result)
                page.locator('.system-sidebar [data-entry-last]').click()
                assert page.locator('.system-sidebar [data-entry-last]').get_attribute("data-clicked") == "true"
        browser.close()
    print("sidebar-scroll-layout: 20 viewport/surface cases passed; no screenshots")


if __name__ == "__main__":
    run()
