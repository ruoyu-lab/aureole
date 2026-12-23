// 编辑器和组件目录共用同一份可交互视图。所有文件来自显式传入的内存映射。
import { WebWindow, preview_font } from "./browser.js";
import { loadAssets } from "./assets.js";
import { mount } from "./host.js";

let fonts;
function loadFonts() {
    fonts ??= Promise.all([loadAssets(), fetch(new URL("./PreviewSC.ttf", import.meta.url))]).then(async ([latin, sc]) => {
        preview_font(latin);
        if (!sc.ok) throw Error("预览字体不可用");
        const family = preview_font(new Uint8Array(await sc.arrayBuffer()));
        return family;
    }).catch(error => {
        fonts = null;
        throw error;
    });
    return fonts;
}

export function renderer(canvas, status, inspect) {
    let active, version = 0, family, stopped = false;
    function dispose() {
        ++version;
        stopped = true;
        active?.stop();
        active = undefined;
        canvas.removeEventListener("pointerdown", pressed);
    }
    function reveal(event) {
        const raw = active?.view.preview_location();
        if (raw) inspect(JSON.parse(raw), event);
    }
    // 宿主先在本次事件中同步分发指针，微任务紧随其后读取，避免连续点击时前一次定时器抢走后一次的位置。
    const pressed = e => queueMicrotask(() => {
        if (!stopped) reveal(e);
    });
    canvas.addEventListener("pointerdown", pressed);

    async function render(doc, reset = false) {
        const id = ++version;
        const started = performance.now();
        try {
            family ??= await loadFonts();
            if (id !== version || stopped) return;
            const { entry, files, state, dark } = doc;
            const base = active?.doc;
            const changed = Object.keys(files).filter(k => files[k] !== base?.files[k]);
            if (!reset && base && entry === base.entry && state === base.state && changed.length <= 1
                && Object.keys(base.files).length === Object.keys(files).length
                && Object.keys(files).every(k => Object.hasOwn(base.files, k))) {
                if (changed.length) active.input("preview_change", changed[0], files[changed[0]]);
                if (dark !== base.dark) active.input("preview_theme", dark);
                active.doc = doc;
            } else {
                const view = WebWindow.preview(entry, JSON.stringify(files), state, family, dark);
                active?.stop();
                const next = { view, doc };
                active = next;
                next.stop = mount(canvas, view, {
                    backend: "cpu", workers: "local",
                    onReady: input => { next.input = input; },
                    onError: error => { if (active === next) status(String(error)); },
                });
            }
            status(null, performance.now() - started);
        } catch (e) {
            if (id === version && !stopped) status(String(e));
        }
    }
    return {
        render, dispose,
        async font(bytes) {
            await loadFonts();
            family = preview_font(new Uint8Array(bytes));
        },
    };
}
