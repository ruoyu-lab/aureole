import { initSync, BandRenderer } from "./browser.js";

// 每个 Worker 只处理一个在途分块，发送像素后立即放弃视图。
let renderer, pixels, profiling, copyStart;
const sink = {
    putPatch(bytes) {
        if (profiling) copyStart = performance.now();
        if (pixels?.length !== bytes.length) pixels = new Uint8Array(bytes.length);
        pixels.set(bytes);
    },
};
self.onmessage = ({ data }) => {
    try {
        profiling = data.profile;
        const entered = profiling && performance.now();
        if (!renderer) {
            initSync({ module: data.module });
            renderer = new BandRenderer(data.count);
        }
        const start = profiling && performance.now();
        pixels = data.reuse;
        renderer.render_to(data.packet, data.top, data.bottom, sink);
        const end = profiling && performance.now();
        const stats = data.stats ? renderer.stats() : null;
        const reply = { pixels, stats, top: data.top };
        if (profiling) {
            reply.queueMs = Math.max(0, performance.timeOrigin + entered - data.sent);
            reply.cost = end - start;
            reply.copyMs = end - copyStart;
            reply.finished = performance.timeOrigin + performance.now();
        }
        postMessage(reply, [pixels.buffer]);
    } catch (e) {
        postMessage({ error: String(e) });
    } finally {
        pixels = null;
    }
};
