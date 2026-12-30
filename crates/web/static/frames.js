// 两种线程共用同一条绘制路径。像素、命令和图集始终留在拥有画布的线程。
import { bandSurface } from "./bands.js";
import { createGPU } from "./gpu.js";

export async function selectGPU(backend) {
    if (backend === "cpu" || !navigator.gpu) return null;
    try {
        return await createGPU();
    } catch (error) {
        console.warn("Aureole: falling back to CPU", error);
        return null;
    }
}

export function surface(canvas, gpu, workers = "auto") {
    if (gpu) gpu.attach(canvas);
    const context = gpu ? null : canvas.getContext("2d");
    if (!gpu && !context) throw Error("Canvas 2D unavailable");
    // 像素指向本次 WASM 调用的内存。只在 putPatch 中同步使用，不能缓存或跨帧传递。
    let timing = false, prepared, written, patches;
    const sink = {
        putPatch(bytes, x, y, width, height) {
            if (timing && !written) prepared = performance.now();
            written += bytes.length;
            patches++;
            const pixels = new Uint8ClampedArray(bytes.buffer, bytes.byteOffset, bytes.length);
            context.putImageData(new ImageData(pixels, width, height), x, y);
        },
    };
    const single = (view, sample, limit, pool) => {
        const w = view.width(), h = view.height();
        if (canvas.width !== w) canvas.width = w;
        if (canvas.height !== h) canvas.height = h;
        let length;
        if (gpu) {
            const bytes = view.gpu_frame();
            if (!bytes.length) return false;
            if (sample) prepared = performance.now();
            gpu.draw(bytes);
            length = bytes.length;
        } else {
            timing = !!sample;
            written = patches = 0;
            if (limit) {
                const packet = view.present_auto(sink, limit, pool);
                if (packet.length) return packet;
                length = written;
            } else {
                length = view.present_patch(sink);
            }
            if (!length) return false;
        }
        if (sample) {
            const end = performance.now();
            const [hostMs, layoutMs, paintMs, layout, paint, quads, patched, layers, animations, canvasDraws] =
                view.frame_metrics();
            if (!gpu) {
                const [cacheHits, cacheMisses, cacheBytes, cacheRepairs] = view.raster_stats();
                const path = ["idle","single","patch","scroll","bands"][view.cpu_path()];
                Object.assign(sample, { cacheHits, cacheMisses, cacheBytes, cacheRepairs, workers: 1, path, patches });
            }
            Object.assign(sample, {
                backend: gpu ? "webgpu" : "cpu", width: w, height: h, bytes: length,
                workMs: end - sample.start, wasmMs: prepared - sample.start, submitMs: end - prepared,
                hostMs, layoutMs, paintMs, layout: !!layout, paint: !!paint,
                quads, patched, layers, animations, canvasDraws,
                patchPixels: gpu ? null : length / 4,
            });
        }
        return true;
    };
    if (gpu) return single;
    const auto = workers === "auto";
    const cores = navigator.hardwareConcurrency || 2;
    const cap = auto && navigator.deviceMemory && navigator.deviceMemory <= 2 ? 2 : 8;
    const count = globalThis.Worker ? Math.min(cores, cap, auto ? cores : Math.floor(Number(workers))) : 1;
    return auto || count > 1 ? bandSurface(context, count, single, auto) : single;
}

// 失去 GPU 时只换画布。等待新画布期间保留原窗口、动画时钟和输入队列。
export function frameLoop(view, gpu, { cursor, replace, error, onFrames, workers, dom }) {
    // 只开启分析时读计时器和帧统计。连续动画分批回传，静止前交出尾批。
    if (onFrames) view.set_profiling(true);
    let visible = true;
    let previous, inputTime, batch = [], sent = 0;
    let pending = null, timer, draw, stopped = false, lastCursor, drawing = false, again = false;
    function cancel() {
        if (pending !== null) cancelAnimationFrame(pending);
        pending = null;
        clearTimeout(timer);
    }
    function wake() {
        if (stopped || !visible) return;
        clearTimeout(timer);
        if (drawing) { again = true; return; }
        if (draw && pending === null) pending = requestAnimationFrame(frame);
    }
    function failed(reason) {
        if (stopped) return;
        cancel();
        draw?.stop?.();
        draw = null;
        if (!gpu) return error(reason);
        const device = gpu;
        gpu = null;
        device.destroy();
        console.warn("Aureole: falling back to CPU", reason);
        replace();
    }
    async function frame() {
        pending = null;
        if (stopped || !visible || !draw) return;
        let completed;
        try {
            const start = onFrames && performance.now();
            const sample = onFrames && { start, at: performance.timeOrigin + start };
            const input = inputTime;
            inputTime = undefined;
            let rendered = draw(view, sample);
            if (rendered instanceof Promise) {
                drawing = true;
                try { rendered = await rendered; } finally { drawing = false; }
                if (stopped) return;
                if (!visible) {
                    view.release_caches();
                    draw?.trim?.();
                    return;
                }
            }
            if (onFrames) {
                const continuous = view.delay() === 0;
                if (rendered) {
                    sample.intervalMs = previous == null ? null : start - previous;
                    sample.inputMs = input == null ? null : Math.max(0, sample.at + sample.workMs - input);
                    batch.push(sample);
                }
                previous = continuous && rendered ? start : undefined;
                if (batch.length && (!continuous || start - sent >= 125 || batch.length >= 32)) {
                    completed = batch;
                    batch = [];
                    sent = start;
                }
            }
            if (dom) {
                const update = view.take_dom_update();
                if (update) dom(update);
            }
            const value = view.cursor();
            if (lastCursor !== value) {
                lastCursor = value;
                cursor(value);
            }
            const delay = view.delay();
            if (again || delay === 0) { again = false; wake(); }
            else if (delay > 0) timer = setTimeout(wake, Math.min(delay, 2147483647));
        } catch (e) {
            failed(e);
            return;
        }
        // 使用方分析回调抛错不应触发设备丢失恢复，回调中也可以安全地卸载窗口。
        if (completed) onFrames(completed);
    }
    if (gpu) {
        gpu.device.lost.then((info) => {
            if (gpu) failed(info.message || info.reason);
        });
        gpu.device.addEventListener("uncapturederror", (e) => {
            if (gpu) failed(e.error.message);
        });
    }
    return {
        visible(value) {
            if (stopped || visible === value) return;
            visible = value;
            if (visible) return wake();
            cancel();
            previous = inputTime = undefined;
            again = false;
            if (!drawing) view.release_caches();
            draw?.trim?.();
        },
        attach(canvas) {
            if (stopped) return;
            try {
                lastCursor = undefined;
                if (dom) view.attach_dom();
                draw = surface(canvas, gpu, workers);
                wake();
            } catch (e) {
                failed(e);
            }
        },
        markInput(at) {
            inputTime ??= at;
        },
        input(method, ...args) {
            if (stopped) return false;
            const handled = view[method](...args);
            wake();
            return handled;
        },
        stop() {
            if (stopped) return;
            stopped = true;
            cancel();
            draw?.stop?.();
            draw = null;
            if (onFrames) view.set_profiling(false);
            gpu?.destroy();
            view.free();
        },
    };
}
