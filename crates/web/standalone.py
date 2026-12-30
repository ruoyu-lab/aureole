"""将静态资源、共用的原生着色器和字体嵌入离线示例及对照页。"""
import base64
import html
import json
from pathlib import Path
import sys

folder = Path(sys.argv[1])


def data(name):
    return base64.b64encode((folder / name).read_bytes()).decode("ascii")


def inline(source):
    # 构建只使用本地模块，入口负责按依赖顺序合并。
    return "\n".join(line for line in source.splitlines() if not line.lstrip().startswith("import "))


shaders = Path(__file__).resolve().parents[1] / "render/src/shaders"
wgsl = "\n".join((shaders / name).read_text() for name in ("srgb.wgsl", "quad.wgsl"))
shader = "export const quadSource = " + json.dumps(wgsl) + ";\n"
(folder / "shader.js").write_text(shader)
module = (folder / "browser.js").read_text()
license_text = html.escape((folder / "FiraSans-LICENSE.txt").read_text())
# 单文件只存一份 WASM 和字体。Worker 从同一模块启动，在使用资源的线程解码。
# 组件站的壳和画布复用同一份字节，离线打开时不请求同目录的字体文件。
register_font = 'document.fonts.add(new FontFace("Fira", embeddedFont));' if "--playground" in sys.argv[2:] else ""
init = f"""
function spawnWorker() {{
    const source = document.getElementById("aureole-module").textContent;
    const url = URL.createObjectURL(new Blob([source], {{type:"text/javascript"}}));
    try {{
        return new Worker(url, {{type:"module", name:"Aureole"}});
    }} finally {{
        URL.revokeObjectURL(url);
    }}
}}
let embeddedFont;
async function loadAssets() {{
    if (embeddedFont) return embeddedFont;
    const unpack = s => {{
        if (Uint8Array.fromBase64) return Uint8Array.fromBase64(s);
        const bytes = atob(s), out = new Uint8Array(bytes.length);
        for (let i = 0; i < bytes.length; i++) out[i] = bytes.charCodeAt(i);
        return out;
    }};
    // 大模块必须异步编译，主线程同步实例化有大小上限。
    await __wbg_init({{module_or_path:unpack("{data('browser_bg.wasm')}")}});
    embeddedFont = unpack("{data('FiraSans-Regular.ttf')}");
    {register_font}
    return embeddedFont;
}}
"""


def playground():
    page = (folder / "index.html").read_text()
    page = page.replace('./mark.svg', 'data:image/svg+xml;base64,' + data('mark.svg'))
    styles = (folder / 'playground.css').read_text().replace('@font-face{font-family:Fira;src:url(./FiraSans-Regular.ttf)}', '')
    page = page.replace('<link rel="stylesheet" href="./playground.css">', '<style>' + styles + '</style>')
    sources = [module, shader, init]
    for name in ("gpu.js", "bands.js", "frames.js", "scenes.js", "dom.js", "host.js", "preview.js", "catalog.js", "playground.js"):
        js = inline((folder / name).read_text())
        if name == "preview.js":
            js = js.replace('new URL("./PreviewSC.ttf", import.meta.url)', '"data:font/ttf;base64,' + data("PreviewSC.ttf") + '"')
        sources.append(js)
    page = page.replace('<script type="module" src="./playground.js"></script>', '<script type="module">' + "\n".join(sources) + '</script>')
    sc_license = html.escape((folder / "PreviewSC-LICENSE.txt").read_text())
    page = page.replace("</body>", f'<template id="font-licenses">{license_text}\n{sc_license}</template></body>')
    (folder.parent / "Aureole-Playground.html").write_text(page)


if "--playground" in sys.argv[2:]:
    playground()
    sys.exit(0)


def bundle(entry, target, script):
    prefix, body = (folder / entry).read_text().split('<script type="module">', 1)
    band_module = module + "\n" + inline((folder / "band-worker.js").read_text())
    # 子线程只需绑定脚本，编译好的 WASM 模块经结构化克隆传入。
    band_spawn = """
function spawnBand() {
    const url = URL.createObjectURL(new Blob([""" + json.dumps(band_module) + """], {type:"text/javascript"}));
    try {
        return new Worker(url, {type:"module", name:"Aureole raster"});
    } finally {
        URL.revokeObjectURL(url);
    }
}
"""
    sources = [module, shader, init, band_spawn]
    for name in ("gpu.js", "bands.js", "frames.js", "scenes.js", "measure.js", "metrics.js", "dom.js", script):
        sources.append(inline((folder / name).read_text()))
    worker = inline((folder / "worker.js").read_text())
    sources.extend(['if (typeof document === "undefined") {', worker, '} else {',
                    inline(body).replace("</script>", "}\n</script>")])
    page = prefix + '<script type="module" id="aureole-module">\n' + "\n".join(sources)
    page = page.replace("</html>", f'<template id="FiraSans-license">{license_text}</template></html>')
    (folder.parent / target).write_text(page)


bundle("index.html", "Aureole-Web.html", "host.js")
bundle("benchmark.html", "Aureole-Benchmark.html", "benchmark.js")
bundle("profiler.html", "Aureole-Profiler.html", "host.js")
