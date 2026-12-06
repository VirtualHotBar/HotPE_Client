"""Measure key legacy UI geometry and browser font fallback."""

SELECTORS = [
    "body",
    "header",
    "header .semi-input-wrapper",
    "header input",
    ".semi-layout-sider",
    ".semi-navigation-item",
    ".semi-badge-count",
    "main",
    "main h2",
    "main h3",
]
FONT_SAMPLES = {
    "title": "header .semi-navigation-header span",
    "heading": "main h2",
    "emoji": "main span[style*='emoji']",
}


def measure_home(page):
    geometry = page.evaluate(
        """selectors => Object.fromEntries(selectors.flatMap(selector => {
            const node = document.querySelector(selector);
            if (!node) return [];
            const bounds = node.getBoundingClientRect();
            const style = getComputedStyle(node);
            return [[selector, {
                x: bounds.x,
                y: bounds.y,
                width: bounds.width,
                height: bounds.height,
                font: style.fontFamily,
                fontSize: style.fontSize,
                fontWeight: style.fontWeight,
                background: style.backgroundColor
            }]];
        }))""",
        SELECTORS,
    )
    cdp = page.context.new_cdp_session(page)
    try:
        cdp.send("DOM.enable")
        cdp.send("CSS.enable")
        document_id = cdp.send("DOM.getDocument")["root"]["nodeId"]
        fonts = {}
        for name, selector in FONT_SAMPLES.items():
            node = cdp.send("DOM.querySelector", {"nodeId": document_id, "selector": selector})
            if node.get("nodeId"):
                fonts[name] = cdp.send("CSS.getPlatformFontsForNode", node)["fonts"]
    finally:
        cdp.detach()
    return {"geometry": geometry, "fonts": fonts}
