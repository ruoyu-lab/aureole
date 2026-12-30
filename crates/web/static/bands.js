// 由常驻模块 Worker 分担大面积 CPU 光栅化。父线程仍独占元素树和画布。
// 一次只提交一帧，收到全部行以后再提交画布，避免新旧帧拼接。
import { spawnBand } from "./spawn.js";

export function bandSurface(context, limit, single, auto) {
    const workers = [];
    let stopped = false, fallback = false, retire, pending;
    function finish(error) {
        if (!pending) return;
        const frame = pending;
        pending = null;
        clearTimeout(frame.timer);
        if (error) frame.reject(error);
        else frame.resolve(frame.parts);
    }
    function release() {
        clearTimeout(retire);
        finish(Error("CPU workers stopped"));
        for (const w of workers) {
            w.onmessage = w.onerror = w.onmessageerror = null;
            w.terminate();
        }
        workers.length = 0;
    }
    // 一个窗口只有一帧在途。每个线程只安装一次回调，全帧共用一个超时计时器。
    function addWorker(i) {
        const worker = spawnBand();
        worker.onerror = event => {
            event.preventDefault();
            finish(Error(event.message || "CPU worker failed"));
        };
        worker.onmessageerror = () => finish(Error("CPU worker message unavailable"));
        worker.onmessage = ({data}) => {
            if (!pending || workers[i] !== worker) return;
            if (data.error) return finish(Error(data.error));
            if (pending.profile) data.arrived = performance.timeOrigin + performance.now();
            worker.reuse = data.pixels;
            pending.parts[i] = data;
            if (--pending.remaining === 0) {
                if (pending.profile) data.last = true;
                finish();
            }
        };
        workers.push(worker);
    }
    function submit(packet, module, h, profile) {
        return new Promise((resolve, reject) => {
            const count = workers.length;
            pending = {
                resolve, reject, profile, remaining: count, parts: new Array(count),
                timer: setTimeout(() => finish(Error("CPU worker timed out")), 15000),
            };
            for (let i = 0; i < count; i++) {
                const worker = workers[i], reuse = worker.reuse;
                worker.reuse = null;
                worker.postMessage({
                    packet, module, count, profile, stats: auto || profile, reuse,
                    sent: profile ? performance.timeOrigin + performance.now() : 0,
                    top: Math.floor(h * i / count), bottom: Math.floor(h * (i+1) / count),
                }, reuse ? [reuse.buffer] : []);
            }
        });
    }
    function draw(view, sample) {
        if (fallback) return single(view, sample);
        const w = view.width(), h = view.height();
        if (!auto && (h < limit || w * h < 128 * 1024)) {
            release();
            return single(view, sample);
        }
        // 在 Rust 中只推进一次。局部和整帧串行在此处已经同步写入画布。
        const start = sample?.start ?? performance.now();
        const packet = auto ? single(view, sample, limit, workers.length) : view.band_frame();
        if (typeof packet === "boolean") {
            if (packet) view.report_cpu(performance.now() - start, (sample?.cacheHits ?? view.raster_stats()[0]) > 0);
            return packet;
        }
        if (!packet.length) return false;
        return dispatch(view, sample, packet, w, h, start);
    }
    async function dispatch(view, sample, packet, w, h, start) {
        try {
            clearTimeout(retire);
            const count = auto ? view.band_count() : limit;
            if (count !== workers.length) release();
            const module = workers.length ? undefined : view.compiled_module();
            while (workers.length < count) addWorker(workers.length);
            const startWorkers = sample && performance.now();
            const parts = await submit(packet, module, h, !!sample);
            // 缩放期间旧的结果已经过期，resize 会请求匹配新尺寸的一帧。
            if (stopped) return false;
            if (auto) retire = setTimeout(release, 5000);
            if (view.width() !== w || view.height() !== h) return false;
            if (auto) {
                // 只对可滚动的窗口同步底图。下一帧滚动时可立即使用本地窄带重绘。
                view.retain_bands({ copyBands(dest) {
                    for (const {pixels, top} of parts) dest.set(pixels, top * w * 4);
                }});
            }
            const prepared = sample && performance.now();
            const canvas = context.canvas;
            if (canvas.width !== w) canvas.width = w;
            if (canvas.height !== h) canvas.height = h;
            for (const {pixels, top} of parts) {
                const rgba = new Uint8ClampedArray(pixels.buffer, pixels.byteOffset, pixels.length);
                context.putImageData(new ImageData(rgba, w), 0, top);
            }
            if (auto) view.report_cpu(performance.now() - start, parts.some(p => p.stats[0] > 0));
            if (sample) {
                const end = performance.now();
                const [hostMs, layoutMs, paintMs, layout, paint, quads, patched, layers, animations, canvasDraws] =
                    view.frame_metrics();
                const sum = i => parts.reduce((total, part) => total + part.stats[i], 0);
                // 以最后返回的分块为准，避免把并行工作的各段时间相加。
                const lastLane = parts.findIndex(p => p.last);
                Object.assign(sample, {
                    backend: "cpu", path: "bands", patches: count, width: w, height: h, bytes: w*h*4, patchPixels: w*h, workers: count,
                    workMs: end - sample.start, wasmMs: prepared - sample.start, submitMs: end - prepared,
                    hostMs, layoutMs, paintMs, layout: !!layout, paint: !!paint,
                    quads, patched, layers, animations, canvasDraws,
                    cacheHits: sum(0), cacheMisses: sum(1), cacheBytes: sum(2), cacheRepairs: sum(3),
                    distributionMs: startWorkers - start, laneMs: parts.map(p => p.cost),
                    packetBytes: packet.length, lastLane,
                    laneQueueMs: parts.map(p => p.queueMs), laneCopyMs: parts.map(p => p.copyMs),
                    laneReturnMs: parts.map(p => Math.max(0, p.arrived - p.finished)),
                    laneTotalMs: parts.map(p => Math.max(0, p.arrived - performance.timeOrigin - startWorkers)),
                });
            }
            return true;
        } catch (e) {
            release();
            if (stopped) return false;
            fallback = true;
            console.warn("Aureole: falling back to local CPU", e);
            // 切换路径时 WebWindow 会重建图集和整帧，应用状态不变。
            return single(view, sample);
        }
    }
    draw.trim = () => { if (!pending) release(); };
    draw.stop = () => { stopped = true; release(); };
    return draw;
}
