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
    canvas.replaceWith(next);
    if (focused) next.focus({ preventScroll: true });
    return next;
}

function listen(canvas, dispatch, preventDefault, initialSize = [], markInput) {
    const input = !markInput ? dispatch : (...event) => {
        if (event[0] !== "resize" && event[0] !== "focus") {
            markInput(performance.timeOrigin + performance.now());
        }
        return dispatch(...event);
    };
    const listeners = new AbortController();
    const on = (target, type, fn) => target.addEventListener(type, fn, { signal: listeners.signal });
    // resize 事件和 ResizeObserver 常在同一帧到达。只提交最后的尺寸。
    let size = initialSize;
    function resize() {
        const next = sizeOf(canvas);
        if (!next[0] || !next[1] || next.every((v, i) => size[i] === v)) return;
        input("resize", ...next);
        size = next;
    }
    const observer = new ResizeObserver(resize);
    observer.observe(canvas);
    resize();
    on(window, "resize", resize);
    // 跨屏时逻辑尺寸可能完全没变。
    function watchScale() {
        matchMedia(`(resolution: ${devicePixelRatio}dppx)`).addEventListener("change", () => {
            resize();
            watchScale();
        }, { once: true, signal: listeners.signal });
    }
    watchScale();
    for (const kind of ["down", "move", "up", "leave", "cancel"]) {
        on(canvas, "pointer" + kind, (e) => {
            if (!e.isPrimary) return;
            if (kind === "down") {
                canvas.focus({ preventScroll: true });
                canvas.setPointerCapture(e.pointerId);
            }
            const box = canvas.getBoundingClientRect();
            if (kind === "cancel") {
                input("focus", false);
                input("focus", document.activeElement === canvas);
            } else {
                input("pointer", kind, e.clientX - box.left, e.clientY - box.top, e.button);
            }
        });
    }
    on(canvas, "wheel", (e) => {
        const unit = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? canvas.clientHeight : 1;
        if (input("wheel", e.deltaX * unit, e.deltaY * unit) ?? preventDefault(e)) e.preventDefault();
    });
    for (const type of ["keydown", "keyup"]) {
        on(canvas, type, (e) => {
            if (e.isComposing) return;
            const bits = e.shiftKey | (e.ctrlKey << 1) | (e.altKey << 2) | (e.metaKey << 3);
            if (input("key", e.key, type === "keydown", bits) ?? preventDefault(e)) e.preventDefault();
        });
    }
    on(canvas, "compositionend", (e) => {
        input("commit", e.data);
    });
    on(canvas, "focus", () => {
        input("focus", true);
    });
    on(canvas, "blur", () => {
        input("focus", false);
    });
    return () => {
        listeners.abort();
        observer.disconnect();
    };
}

// 已有 Rust 窗口继续走主线程，同步决定键盘和滚轮事件是否由应用消费。
export function mount(canvas, view, { backend = "auto", workers = "auto", onFrames, onError = console.error } = {}) {
    let loop, unbind, disposed = false;
    function attach(name) {
        canvas.dataset.thread = "main";
        canvas.dataset.backend = name;
        unbind = listen(canvas, loop.input, undefined, [], onFrames && loop.markInput);
        loop.attach(canvas);
    }
    function run(gpu) {
        if (disposed) return gpu?.destroy();
        loop = frameLoop(view, gpu, {
            cursor: value => canvas.style.cursor = value,
            replace() {
                unbind();
                canvas = replaceCanvas(canvas);
                attach("cpu");
            },
            error: onError, workers, onFrames,
        });
        attach(gpu ? "webgpu" : "cpu");
    }
    if (backend === "cpu" || !navigator.gpu) run(null);
    else selectGPU(backend).then(run).catch(onError);
    return () => {
        if (disposed) return;
        disposed = true;
        unbind?.();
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
            const continuous = event[0] === "resize" || (event[0] === "pointer" && event[1] === "move");
            if (!continuous || !pending) return send(event, continuous);
            if (latest && latest[0] !== event[0]) return send(event, false);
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
export function mountApp(canvas, {
    thread = "auto", backend = "auto", scene, workers = "auto", preventDefault = ownsKey, onFrames, onError = console.error,
} = {}) {
    let worker, timeout, unbind, stopMain, disposed = false, transferred = false;
    function release() {
        clearTimeout(timeout);
        unbind?.();
        worker?.terminate();
        worker = null;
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
        if (transferred) canvas = replaceCanvas(canvas);
        try {
            const font = await loadAssets();
            if (!disposed) stopMain = mount(canvas, startScene(scene, font, sizeOf(canvas)), { backend, workers, onFrames, onError });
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
        const size = sizeOf(canvas);
        let running = false;
        function fail(reason) {
            if (!worker) return;
            if (!running) return main(reason);
            // 已经交互过的窗口不能悄悄重建，避免把状态重置成初值。
            dispose();
            onError(reason);
        }
        function attach(name) {
            const offscreen = canvas.transferControlToOffscreen();
            transferred = true;
            worker.postMessage({ type: "attach", canvas: offscreen }, [offscreen]);
            canvas.dataset.thread = "worker";
            canvas.dataset.backend = name;
            unbind = listen(canvas, queue.push, preventDefault, running ? [] : size, onFrames && queue.markInput);
        }
        worker.onerror = e => fail(e.message || "Worker unavailable");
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
                    case "cursor":
                        // 第一帧画完才算初始化成功。此后只在光标变化时传消息。
                        running = true;
                        canvas.style.cursor = data.value;
                        break;
                    case "ack":
                        queue.ack();
                        break;
                    case "replace":
                        unbind();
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
