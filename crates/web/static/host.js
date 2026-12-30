import { bindDocument } from "./dom.js";
import { startScene } from "./scenes.js";
import { loadAssets } from "./assets.js";
import { frameLoop, selectGPU } from "./frames.js";
import { spawnWorker } from "./spawn.js";

function sizeOf(canvas) {
    return [canvas.clientWidth, canvas.clientHeight, devicePixelRatio];
}

// 已绑定上下文或交给 Worker 的元素不能再绑定其他上下文。
function replaceCanvas(canvas) {
    const focused = document.activeElement === canvas;
    const next = canvas.cloneNode(false);
    delete next.dataset.thread;
    delete next.dataset.backend;
    next.style.cursor = "";
    canvas.replaceWith(next);
    if (focused) next.focus({ preventScroll: true });
    return next;
}

function listen(canvas, dispatch, preventDefault, initialSize, markInput, setVisible) {
    // 同时按下的手指独立持有捕获，系统收走一根手指不会清除其他手指。
    const contacts = new Set();
    function cancelTouch(id) {
        if (contacts.delete(id)) dispatch("touch", "cancel", id, 0, 0);
    }
    let pressed = null;
    function cancelPointer(id) {
        if (pressed !== null && pressed === id) {
            pressed = null;
            dispatch("pointer", "cancel", 0, 0, -1);
        }
    }
    function cancelAll() {
        contacts.forEach(cancelTouch);
        cancelPointer(pressed);
    }
    let size = initialSize, hidden = false, visible, disposed = false;
    const input = (...event) => {
        // 后台仍可能收到代理文本框的迟到事件，卸载后也可能有剪贴板回调。
        if (disposed || visible === false) return false;
        if (event[0] === "focus" && !event[1]) cancelAll();
        if (markInput && event[0] !== "resize" && event[0] !== "focus") {
            markInput(performance.timeOrigin + performance.now());
        }
        return dispatch(...event);
    };
    const listeners = new AbortController();
    const on = (target, type, fn, capture = false) => target.addEventListener(type, fn, { capture, signal: listeners.signal });
    const bridge = bindDocument(canvas, input, on, preventDefault);
    // resize 事件和 ResizeObserver 常在同一帧到达。只提交最后的尺寸。
    function resize() {
        if (disposed) return;
        const next = sizeOf(canvas);
        const active = !hidden && !document.hidden && next[0] > 0 && next[1] > 0;
        const resuming = active && visible === false;
        if (active !== visible) {
            bridge.setVisible(active);
            if (!active) {
                cancelAll();
                // 页面冻结和画布折叠都可能跳过 DOM blur。先送出清理事件再暂停。
                if (bridge.ownsFocus()) input("focus", false);
            }
            visible = active;
            setVisible(active);
        }
        if (active && next.some((v, i) => size[i] !== v)) {
            input("resize", ...next);
            size = next;
        }
        if (resuming && document.hasFocus() && bridge.ownsFocus()) input("focus", true);
    }
    const observer = new ResizeObserver(resize);
    observer.observe(canvas);
    on(document, "visibilitychange", resize);
    on(window, "pagehide", () => { hidden = true; resize(); });
    on(window, "pageshow", () => { hidden = false; resize(); });
    on(window, "resize", resize);
    on(window, "blur", cancelAll);
    resize();
    // 跨屏时逻辑尺寸可能完全没变。
    function watchScale() {
        matchMedia(`(resolution: ${devicePixelRatio}dppx)`).addEventListener("change", () => {
            resize();
            watchScale();
        }, { once: true, signal: listeners.signal });
    }
    watchScale();
    on(canvas, "lostpointercapture", e => {
        cancelTouch(e.pointerId);
        cancelPointer(e.pointerId);
    });
    for (const kind of ["down", "move", "up", "leave", "cancel"]) {
        on(canvas, "pointer" + kind, e => {
            const touch = e.pointerType === "touch";
            const id = e.pointerId;
            if (!visible || (!touch && !e.isPrimary)) return;
            if (touch) {
                if (kind === "leave") return;
                if (kind === "cancel") return cancelTouch(id);
                if ((kind === "down") === contacts.has(id)) return;
            }
            if (!touch && kind === "cancel") return cancelPointer(id);
            if (!touch && kind === "up" && pressed !== id) return;
            const box = canvas.getBoundingClientRect();
            if (!box.width || !box.height || !canvas.clientWidth || !canvas.clientHeight) {
                cancelAll();
                return;
            }
            if (kind === "down") {
                if (!bridge.ownsFocus()) canvas.focus({preventScroll: true});
                // 捕获前指针可能已被系统取消。没有捕获时仍按元素的正常事件顺序处理。
                try { canvas.setPointerCapture(id); }
                catch (error) { if (error.name !== "NotFoundError") throw error; }
            }
            const x = (e.clientX - box.left) * canvas.clientWidth / box.width;
            const y = (e.clientY - box.top) * canvas.clientHeight / box.height;
            if (touch) {
                if (kind === "down") contacts.add(id);
                if (kind === "up") contacts.delete(id);
                input("touch", kind, id, x, y);
            } else {
                if (kind === "down") pressed = id;
                if (kind === "up") pressed = null;
                input("pointer", kind, x, y, e.button);
            }
        });
    }
    on(canvas, "wheel", (e) => {
        if (!visible) return;
        const unit = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? canvas.clientHeight : 1;
        if (input("wheel", e.deltaX * unit, e.deltaY * unit) ?? preventDefault(e)) e.preventDefault();
    });
    return {
        update: bridge.update,
        dispose() {
            disposed = true;
            cancelAll();
            listeners.abort();
            observer.disconnect();
            if (bridge.ownsFocus()) canvas.focus({preventScroll: true});
            bridge.dispose();
        },
    };
}

// 已有 Rust 窗口继续走主线程，同步决定键盘和滚轮事件是否由应用消费。
export function mount(canvas, view, { backend = "auto", workers = "auto", onFrames, onReady, onError = console.error, preventDefault } = {}) {
    let loop, unbind, disposed = false;
    function attach(name) {
        canvas.dataset.thread = "main";
        canvas.dataset.backend = name;
        unbind = listen(canvas, loop.input, preventDefault, [], onFrames && loop.markInput, loop.visible);
        loop.attach(canvas);
    }
    function run(gpu) {
        if (disposed) return gpu?.destroy();
        loop = frameLoop(view, gpu, {
            cursor: value => canvas.style.cursor = value,
            dom: update => unbind.update(update),
            replace() {
                unbind.dispose();
                canvas = replaceCanvas(canvas);
                attach("cpu");
            },
            error: onError, workers, onFrames,
        });
        attach(gpu ? "webgpu" : "cpu");
        onReady?.(loop.input);
    }
    if (backend === "cpu" || !navigator.gpu) run(null);
    else selectGPU(backend).then(run).catch(onError);
    return () => {
        if (disposed) return;
        disposed = true;
        unbind?.dispose();
        if (loop) loop.stop();
        else view.free();
    };
}

// 连续移动、缩放时只保留最后一个待发送样本。离散输入不等确认，连同之前的样本立即发出。
function inputQueue(worker) {
    let pending = false, latest, inputTime;
    function send(event, ack) {
        const events = latest ? [latest, event] : [event];
        latest = undefined;
        if (ack) pending = true;
        worker.postMessage({ type: "input", events, ack, inputTime });
        inputTime = undefined;
    }
    return {
        markInput(at) { inputTime ??= at; },
        push(...event) {
            const continuous = event[0] === "resize" ||
                ((event[0] === "pointer" || event[0] === "touch") && event[1] === "move");
            if (!continuous || !pending) return send(event, continuous);
            if (latest && (latest[0] !== event[0] || (event[0] === "touch" && latest[2] !== event[2]))) {
                return send(event, false);
            }
            latest = event;
        },
        ack() {
            pending = false;
            const event = latest;
            latest = undefined;
            if (event) send(event, true);
        },
    };
}

// Worker 无法同步返回事件处理结果。默认保留页面滚动、Tab 导航和系统快捷键。
function ownsKey(e) {
    return !e.ctrlKey && !e.metaKey && !e.altKey && [" ", "Enter"].includes(e.key);
}

// 入口拥有 WASM 实例，不能把主线程已经创建的 WebWindow 传给另一个线程。
export function mountApp(canvas, options = {}) {
    // 容器在未选中的标签页中时可能没有尺寸。等它进入布局再申请设备和 Worker。
    if (canvas.clientWidth && canvas.clientHeight) return startApp(canvas, options);
    let disposed = false, stop;
    const observer = new ResizeObserver(() => {
        if (disposed || stop || !canvas.clientWidth || !canvas.clientHeight) return;
        observer.disconnect();
        stop = startApp(canvas, options);
    });
    observer.observe(canvas);
    return () => {
        disposed = true;
        observer.disconnect();
        stop?.();
    };
}

function startApp(canvas, {
    thread = "auto", backend = "auto", scene, workers = "auto", preventDefault = ownsKey, onFrames, onError = console.error,
} = {}) {
    const size = sizeOf(canvas);
    let worker, timeout, unbind, stopMain, disposed = false, transferred = false;
    function release() {
        clearTimeout(timeout);
        const previous = worker;
        worker = null;
        if (previous) previous.onmessage = previous.onmessageerror = previous.onerror = null;
        unbind?.dispose();
        unbind = null;
        previous?.terminate();
    }
    function dispose() {
        if (disposed) return;
        disposed = true;
        release();
        stopMain?.();
    }
    async function main(reason) {
        if (reason) console.warn("Aureole: falling back to main thread", reason);
        release();
        if (transferred) {
            canvas = replaceCanvas(canvas);
            transferred = false;
        }
        try {
            const font = await loadAssets();
            if (!disposed) stopMain = mount(canvas, startScene(scene, font, size), { backend, workers, onFrames, onError, preventDefault });
        } catch (e) {
            if (!disposed) onError(e);
        }
    }
    if (thread === "main" || !globalThis.Worker || !canvas.transferControlToOffscreen) {
        main();
        return dispose;
    }
    try {
        worker = spawnWorker();
        const queue = inputQueue(worker);
        let running = false;
        function fail(reason) {
            if (!worker) return;
            if (!running) return main(reason);
            // 控制权已转给失效的 Worker。交还可重新挂载的画布，由应用决定如何恢复业务数据。
            dispose();
            if (transferred) canvas = replaceCanvas(canvas);
            onError(reason, canvas);
        }
        // ready 只表示资源加载完毕。可见页面还需等到第一帧真正提交。
        function visibility(visible) {
            worker.postMessage({ type: "visibility", visible });
            clearTimeout(timeout);
            if (!running && visible) timeout = setTimeout(() => fail(Error("Worker first frame timeout")), 15000);
        }
        function attach(name) {
            const offscreen = canvas.transferControlToOffscreen();
            transferred = true;
            worker.postMessage({ type: "attach", canvas: offscreen, visible: !document.hidden }, [offscreen]);
            canvas.dataset.thread = "worker";
            canvas.dataset.backend = name;
            unbind = listen(canvas, queue.push, preventDefault, running ? [] : size, onFrames && queue.markInput, visibility);
        }
        worker.onerror = e => {
            e.preventDefault();
            fail(Error(e.message || "Worker unavailable"));
        };
        worker.onmessageerror = () => fail(Error("Worker message unavailable"));
        worker.onmessage = ({ data }) => {
            if (!worker) return;
            if (data.type === "frames") return onFrames?.(data.frames);
            try {
                switch (data.type) {
                    case "ready":
                        // 后台标签页可能长时间收不到首个动画帧，不能据此判定 Worker 启动失败。
                        clearTimeout(timeout);
                        attach(data.backend);
                        break;
                    case "dom":
                        unbind.update(data.update);
                        break;
                    case "clipboard":
                        if (typeof data.text === "string" && data.text) {
                            navigator.clipboard?.writeText(data.text).catch(() => {});
                        }
                        break;
                    case "cursor":
                        // 第一帧画完才算初始化成功。此后只在光标变化时传消息。
                        clearTimeout(timeout);
                        running = true;
                        canvas.style.cursor = data.value;
                        break;
                    case "ack":
                        queue.ack();
                        break;
                    case "replace":
                        unbind.dispose();
                        canvas = replaceCanvas(canvas);
                        attach("cpu");
                        break;
                    case "error":
                        fail(Error(data.message));
                        break;
                }
            } catch (e) {
                fail(e);
            }
        };
        timeout = setTimeout(() => main(Error("Worker startup timeout")), 15000);
        worker.postMessage({
            type: "prepare", size, backend, scene, workers, profile: !!onFrames,
            requireGPU: thread === "auto" && backend !== "cpu" && !!navigator.gpu,
        });
    } catch (e) {
        main(e);
    }
    return dispose;
}
