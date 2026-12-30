// 在 Node 中加载实际的浏览器产物，检查输入、动画终点、空闲和高分屏。
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import {join} from "node:path";
import {setTimeout as wait} from "node:timers/promises";

const base = join(process.env.CARGO_TARGET_DIR || "target", "aureole-web");
const read = file => readFile(join(base,file));
const source = (await read("browser.js")).toString("base64");
const api = await import("data:text/javascript;base64," + source);
const {memory} = api.initSync({module:await read("browser_bg.wasm")});
const fontBytes = await read("FiraSans-Regular.ttf");
let warmed;
for (let i = 1; i <= 200; i++) {
    const instance = api.start(fontBytes, 500, 360, 1);
    assert.equal(instance.frame().length, 500 * 360 * 4);
    assert.equal(instance.frame().length, 0);
    instance.free();
    if (i === 20) warmed = memory.buffer.byteLength;
}
// WASM 内存按 64 KiB 一页增长。最后 180 次挂载不能逐次累积字体或窗口状态。
assert.ok(memory.buffer.byteLength <= warmed + 65536, "重复挂载仍在累积内存");
console.log("重复挂载 200 次", warmed, memory.buffer.byteLength);
const view = api.start(fontBytes, 500, 360, 1);
const initial = view.frame();
assert.equal(initial.length,500*360*4);
assert.equal(view.frame().length,0);
assert.ok(view.delay()<0);
const progress = bytes => {
    const row = 202, start = (row*500+124)*4;
    let filled = 0;
    for (let x=0; x<252; x++) if(bytes[start+x*4]<100) filled++;
    return filled;
};
assert.equal(progress(initial),0);
// 反复释放可重建内容后，静止画面需要补画一次且像素一致，随后继续停帧。
for (let i = 0; i < 32; i++) {
    view.release_caches();
    assert.deepEqual(view.frame(), initial);
    assert.equal(view.frame().length, 0);
}
console.log("32 次释放缓存、补画和再次停帧验证通过");
function click(x) {
    view.pointer("down", x, 236, 0);
    view.pointer("up", x, 236, 0);
    view.frame();
}
click(210);
await wait(260);
const added = progress(view.frame());
assert.ok(added>=28 && added<=32, added);
view.key("Enter",true,0);
view.key("Enter",false,0);
view.frame();
await wait(260);
assert.ok(progress(view.frame())>=60);
click(348);
await wait(260);
assert.equal(progress(view.frame()),0);
view.resize(320,350,2);
assert.equal(view.frame().length,640*700*4);
view.free();
console.log("WASM 验证通过");

// 2 倍缩放的局部绘制。把每次更新贴回画布，检查增长、缩短和悬停退出后的最终像素。
const surface = api.start(await read("FiraSans-Regular.ttf"), 500, 360, 2);
const pixels = surface.patch();
assert.equal(pixels.length, 1000 * 720 * 4);
assert.equal(surface.patch().length, 0);
function applyPatch() {
    const bytes = surface.patch();
    const [x, y, w, h] = [surface.patch_x(), surface.patch_y(), surface.patch_width(), surface.patch_height()];
    assert.equal(bytes.length, w*h*4);
    assert.ok(bytes.length < pixels.length/4, "局部交互不应传回整帧");
    for (let row = 0; row < h; row++) {
        pixels.set(bytes.subarray(4*w*row, 4*w*(row+1)), 4*((row+y)*1000+x));
    }
    return bytes.length;
}
for (const x of [210, 348]) {
    surface.pointer("down", x, 236, 0);
    surface.pointer("up", x, 236, 0);
    assert.ok(applyPatch() > 0);
    await wait(260);
    assert.ok(applyPatch() > 0);
    surface.pointer("leave", 0, 0, 0);
    applyPatch();
    surface.resize(500, 360, 2);
    const reference = surface.patch();
    assert.equal(Buffer.compare(pixels, reference), 0, "拼接局部更新和整帧像素不一致");
}
surface.free();
console.log("局部重绘验证通过");

// 同一窗口从 GPU 切换到 CPU 后，图集和根画面必须补齐，计数不能丢失。
const shared = api.start(await read("FiraSans-Regular.ttf"), 500, 360, 1);
const stream = shared.gpu_frame();
assert.equal(new DataView(stream.buffer,stream.byteOffset).getUint32(0,true),1);
assert.equal(shared.gpu_frame().length,0);
shared.pointer("down",210,236,0);
shared.pointer("up",210,236,0);
shared.gpu_frame();
await wait(260);
shared.gpu_frame();
const restored = shared.patch();
assert.equal(restored.length,500*360*4);
assert.equal(progress(restored),added);
assert.ok(shared.gpu_frame().length>0);
shared.free();
console.log("WebGPU 帧协议与后端切换验证通过");

// 用虚拟单调时钟验证实际 WASM 输出的进度条宽度。包含首尾两个采样点。
// 只在本测试进程里换钟，不改变页面的调度方式。
const font = await read("FiraSans-Regular.ttf");
const savedNow = Object.getOwnPropertyDescriptor(performance, "now");
let time = performance.now();
Object.defineProperty(performance, "now", { configurable: true, value: () => time });
try {
    for (const hz of [60, 120, 144, 165, 240]) {
        const ui = api.start(font, 500, 360, 2);
        ui.gpu_frame();
        ui.pointer("down", 210, 236, 0);
        ui.pointer("up", 210, 236, 0);
        const anchor = time;
        let previous = 0;
        for (let i = 1; i <= Math.ceil(hz / 5); i++) {
            time = anchor + i * 1000 / hz;
            const bytes = ui.gpu_frame();
            const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
            const word = i => data.getUint32(i * 4, true);
            assert.equal(word(0), 1);
            assert.equal(word(1), 1, "宽度动画应更新图元");
            // 64 字节协议头、合成层数组、每实例 112 字节。示例的绿色填充高 10。
            const first = 64 + (word(3) + word(7)) * 48;
            let width = 0;
            for (let q = 0; q < word(2); q++) {
                const at = first + q * 112;
                if (data.getFloat32(at + 12, true) === 10 && data.getUint32(at + 64, true) === 0xff627900) {
                    width = data.getFloat32(at + 8, true);
                }
            }
            assert.ok(width > previous, `${hz} Hz 第 ${i} 帧宽度未前进：${previous} → ${width}`);
            previous = width;
        }
        assert.equal(previous, 31.5);
        time += 1000 / hz;
        ui.gpu_frame();
        assert.ok(ui.delay() < 0);
        ui.free();
    }
} finally {
    if (savedNow) Object.defineProperty(performance, "now", savedNow);
    else delete performance.now;
}
console.log("60 / 120 / 144 / 165 / 240 Hz 虚拟时钟验证通过");

// 采集开关不应该额外推进一帧或让静止窗口重新动画。
const monitored = api.start(font, 500, 360, 1);
assert.equal(monitored.frame_metrics().length, 0);
monitored.set_profiling(true);
assert.ok(monitored.gpu_frame().length);
const stats = monitored.frame_metrics();
assert.equal(stats.length, 10);
assert.ok(stats.every(x => Number.isFinite(x) && x >= 0));
assert.equal(stats[3], 1);
assert.equal(stats[4], 1);
assert.ok(stats[5] > 0);
assert.equal(monitored.gpu_frame().length, 0);
assert.equal(monitored.frame_metrics()[3], 0);
monitored.set_profiling(false);
assert.equal(monitored.frame_metrics().length, 0);
assert.ok(monitored.delay() < 0);
monitored.free();

const metrics = await import("data:text/javascript;base64," + (await read("metrics.js")).toString("base64"));
const sample = (workMs, intervalMs) => ({workMs, intervalMs, bytes: 100});
const report = metrics.summarize([sample(2, null), sample(10, 10), sample(11, 15), sample(5, 20)], 100);
assert.equal(report.overBudget, 1);
assert.equal(report.longIntervals, 1);
assert.equal(report.workP95Ms, 11);
assert.equal(report.intervals, 3);
assert.equal(report.bytes, 400);
assert.equal(report.fps, 1000 / 15);
assert.equal(metrics.summarize([], 165).fps, null);
assert.equal(metrics.stability([]).slowestFrame, null);
const deadlines = [30, 31, 1, 1000 / 165, 7].map(finishMs => ({
    finishMs, lateStartMs: finishMs - 1, workMs: 1, missed: finishMs > 1000 / 165,
}));
const timing = metrics.stability(deadlines);
assert.equal(timing.missed, 3);
assert.equal(timing.latestFrame, 2);
assert.equal(timing.slowestFrame, 1);
assert.equal(timing.over30Ms, 0);
assert.equal(metrics.stability([sample(30, 1), sample(31, 1)]).over30Ms, 1);
assert.equal(timing.longestOver165, 2);
assert.equal(timing.wakeP99Ms, 30);
assert.equal(metrics.summarize(deadlines, 165).fps, null);
assert.equal(metrics.stability([sample(4, 20), sample(5, 4)]).slowestFrame, 2);
assert.equal(metrics.percentile(Array.from({length:20}, (_, i) => i + 1), .95), 19);
assert.equal(metrics.csv([{x:'a"b',y:null}],["x","y"]), '\ufeffx,y\r\n"a""b",""\r\n');
console.log("逐帧采样、帧预算与导出验证通过");

// 同步借用的画布路径要与返回独立副本的 patch 完全一致。禁止在回调里重入 WASM。
function patches(borrow) {
    const app = api.tiles(180, 120, 2);
    const samples = [];
    const sink = {
        putPatch(bytes, x, y, width, height) {
            assert.equal(bytes.length, width * height * 4);
            samples.push([x, y, width, height, bytes.slice()]);
        },
    };
    const draw = () => {
        if (borrow) return app.present_patch(sink);
        const bytes = app.patch();
        if (bytes.length) samples.push([app.patch_x(), app.patch_y(), app.patch_width(), app.patch_height(), bytes]);
        return bytes.length;
    };
    assert.equal(draw(), 180 * 120 * 16);
    assert.equal(draw(), 0);
    assert.equal(samples.length, 1);
    app.pointer("down", 50, 36, 0);
    app.pointer("up", 50, 36, 0);
    assert.ok(draw());
    app.resize(200, 150, 1.25);
    assert.equal(draw(), 250 * 188 * 4);
    app.free();
    return samples;
}
assert.deepEqual(patches(true), patches(false));
console.log("同步借用像素、空帧和非整数缩放验证通过");

// 固定时钟，验证真实图文列表包含字形、图片、阴影、渐变和嵌套裁剪。
// 每次只挂载一个窗口。基准每次完整渲染，另一条路径用同步像素和滚动复用。
Object.defineProperty(performance, "now", { configurable: true, value: () => time });
try {
    const scene = api.journal(font, 520, 340, 1);
    const packet = scene.gpu_frame();
    const words = new Uint32Array(packet.buffer, packet.byteOffset, packet.byteLength / 4);
    const types = new Set();
    const first = 16 + (words[3] + words[7]) * 12;
    for (let i = 0; i < words[2]; i++) types.add(words[first + 28 * i + 24]);
    for (const kind of [1, 10, 16]) assert.ok(types.has(kind), "缺少图元 " + kind);
    assert.ok(words[4] > 2 && words[5] > 0);
    scene.free();
    function capture(partial) {
        const ui = api.journal(font, 520, 340, 1);
        const pixels = new Uint8Array(520 * 340 * 4);
        const sink = {
            putPatch(bytes, x, y, width, height) {
                for (let i = 0; i < height; i++) {
                    pixels.set(bytes.subarray(i * width * 4, (i + 1) * width * 4), ((i + y) * 520 + x) * 4);
                }
            },
        };
        const frames = [];
        for (let step = 0; step < 6; step++) {
            time += 16;
            if (step) {
                ui.pointer("down", 160, 180, 0);
                ui.pointer("up", 160, 180, 0);
            }
            if (partial) {
                assert.ok(ui.present_patch(sink));
                frames.push(pixels.slice());
            } else {
                frames.push(ui.frame());
            }
        }
        ui.free();
        return frames;
    }
    const reference = capture(false);
    const actual = capture(true);
    assert.notDeepEqual(actual[0], actual[5]);
    for (const [i, expected] of reference.entries()) {
        assert.ok(Buffer.compare(actual[i], expected) === 0, "图文列表滚动第 " + i + " 帧与全量重绘不一致");
    }
} finally {
    if (savedNow) Object.defineProperty(performance, "now", savedNow);
    else delete performance.now;
}
console.log("图文列表滚动与全量重绘逐像素验证通过");

// 同一图文层，改组透明度应命中，改渐变必须重画。两条路径都必须产生新像素。
for (const scale of [1.25, 2]) {
    for (const repaint of [false, true]) {
        const app = api.journal_motion(font, 480, 320, scale, repaint);
        let previous = app.patch();
        assert.deepEqual([...app.raster_stats()].slice(0, 2), [0, 1]);
        for (let n = 0; n < 4; n++) {
            app.pointer("down", 160, 180, 0);
            app.pointer("up", 160, 180, 0);
            const next = app.patch();
            assert.equal(next.length, previous.length);
            assert.notEqual(Buffer.compare(previous, next), 0);
            const [hits, misses, bytes] = app.raster_stats();
            assert.deepEqual([hits, misses], repaint ? [0, 1] : [1, 0]);
            assert.ok(bytes > 0 && bytes <= 64 * 1024 * 1024);
            previous = next;
        }
        app.free();
    }
}
console.log("非整数缩放、图层透明度复用和渐变失效验证通过");

// 分块使用独立渲染器，按原图行号拼回。验证增量图集、缓存、非整除行和后端回退。
for (const repaint of [false, true]) {
    const count = 4;
    const bands = Array.from({length:count}, () => new api.BandRenderer(count));
    const app = api.journal_motion(font, 524, 357, 1.25, repaint);
    assert.ok(app.compiled_module() instanceof WebAssembly.Module);
    const frames = [];
    const click = v => {
        v.pointer("down", 155, 183, 0);
        v.pointer("up", 155, 183, 0);
    };
    for (let i = 0; i < 4; i++) {
        if (i) click(app);
        const packet = app.band_frame();
        assert.equal(packet[0], 1);
        const h = app.height();
        const parts = bands.map((band, j) => {
            const bytes = band.render(packet, Math.floor(h*j/count), Math.floor(h*(j+1)/count));
            assert.equal(band.stats()[0], Number(!repaint && i > 0));
            return bytes;
        });
        frames.push(Buffer.concat(parts));
    }
    assert.ok(Buffer.compare(app.patch(), frames[3]) === 0, "回到本地 CPU 后丢失图集或状态");
    app.free();
    for (const band of bands) band.free();
    const local = api.journal_motion(font, 524, 357, 1.25, repaint);
    for (const [i, frame] of frames.entries()) {
        if (i) click(local);
        assert.equal(Buffer.compare(local.frame(), frame), 0, "分块拼接与本地整帧不同");
    }
    local.free();
}
console.log("独立分块、增量图集、缓存与 CPU 回退验证通过");

// 让同一棵树依次经过局部更新、分块换色和滚动复用。固定时钟，对照每帧完整重画。
Object.defineProperty(performance, "now", { configurable: true, value: () => time });
try {
    const capture = adaptive => {
        const app = api.journal_mixed(font, 960, 560, 1.5);
        const w = app.width(), h = app.height();
        const out = new Uint8Array(w * h * 4);
        const bands = [], frames = [], paths = new Set();
        const sink = {
            putPatch(bytes,x,y,width,height) {
                for (let i=0; i<height; i++) {
                    out.set(bytes.subarray(i*width*4,(i+1)*width*4), ((y+i)*w+x)*4);
                }
            },
            copyBands(dest) { dest.set(out); },
        };
        for (let i = 0; i <= 24; i++) {
            time += 1000 / 120;
            if (i) {
                app.pointer("down", 220, 160, 0);
                app.pointer("up", 220, 160, 0);
            }
            if (!adaptive) {
                frames.push(app.frame());
                continue;
            }
            if (i === 6) {
                // 本地更新期间释放线程，下一次并行必须重新发送图集。
                for (const b of bands) b.free();
                bands.length = 0;
            }
            const packet = app.present_auto(sink, 4, bands.length);
            paths.add(app.cpu_path());
            if (packet.length) {
                assert.equal(app.cpu_path(), 4);
                const n = app.band_count();
                while (bands.length < n) bands.push(new api.BandRenderer(n));
                for (let j = 0; j < n; j++) {
                    const top = Math.floor(j*h/n);
                    out.set(bands[j].render(packet, top, Math.floor((j+1)*h/n)), top*w*4);
                }
                app.retain_bands(sink);
            }
            app.report_cpu(9, false);
            frames.push(out.slice());
        }
        if (adaptive) for (const path of [2,3,4]) assert.ok(paths.has(path), "缺少调度路径 " + path);
        for (const b of bands) b.free();
        app.free();
        time += 1000;
        return frames;
    };
    const baseline = capture(false), scheduled = capture(true);
    for (const [i, pixels] of baseline.entries()) {
        assert.equal(Buffer.compare(scheduled[i], pixels), 0, "调度切换残影 " + i);
    }
    // 连续换色只发送变化部分。线程重建、本地绘制后必须重新建立完整场景。
    const make = () => api.journal_motion(font, 960, 561, 1.5, true);
    const app = make(), local = make();
    const bands = [], w = app.width(), h = app.height(), out = new Uint8Array(w*h*4);
    const sink = { putPatch(bytes,x,y,width,height) {
        for (let k=0; k<height; k++) {
            out.set(bytes.subarray(k*width*4, (k+1)*width*4), ((y+k)*w+x)*4);
        }
    }};
    for (let i=0; i<8; i++) {
        time += 1000/165;
        if (i) for (const view of [app,local]) {
            view.pointer("down", 200, 160, 0);
            view.pointer("up", 200, 160, 0);
        }
        if (i === 3) {
            for (const b of bands) b.free();
            bands.length = 0;
        }
        const packet = app.present_auto(sink, i === 5 ? 1 : 4, bands.length);
        if (i === 5) assert.equal(packet.length, 0);
        else {
            assert.equal(packet[0], [0,3,6].includes(i) ? 1 : 2, "分块协议帧 " + i);
            if (packet[0] === 2) assert.ok(packet.length < 4096);
            const n = app.band_count();
            while (bands.length < n) bands.push(new api.BandRenderer(n));
            for (let j=0; j<n; j++) bands[j].render_to(packet, Math.floor(j*h/n), Math.floor((j+1)*h/n), sink);
        }
        app.report_cpu(4, false);
        assert.equal(Buffer.compare(out, local.frame()), 0, "分块增量帧 " + i);
    }
    for (const b of bands) b.free();
    app.free();
    local.free();
    const simple = api.tiles(640, 400, 2);
    assert.equal(simple.present_auto({putPatch() {}}, 8, 0).length, 0);
    assert.equal(simple.cpu_path(), 1);
    simple.free();
} finally {
    if (savedNow) Object.defineProperty(performance, "now", savedNow);
    else delete performance.now;
}
console.log("自适应调度、线程重建与混合负载逐帧验证通过");

// 走完一个完整的 32 步周期，覆盖最后一个色标回到初值以及可转移像素缓冲再利用。
{
    const app = api.journal_motion(font, 512, 360, 1, true);
    const band = new api.BandRenderer(1);
    const pixels = new Uint8Array(512 * 360 * 4);
    const sink = { putPatch(bytes, x, y, w, h) {
        assert.deepEqual([x,y,w,h], [0,0,512,360]);
        pixels.set(bytes);
    }};
    let first, last;
    for (let i = 0; i <= 32; i++) {
        if (i) {
            app.pointer("down", 160, 180, 0);
            app.pointer("up", 160, 180, 0);
        }
        band.render_to(app.band_frame(), 0, 360, sink);
        if (!i) first = pixels.slice();
        else {
            assert.equal(band.stats()[3], 1);
            assert.notEqual(Buffer.compare(pixels, last), 0);
        }
        last = pixels.slice();
    }
    assert.equal(Buffer.compare(pixels, first), 0);
    band.free();
    app.free();
}
console.log("连续换色与分块缓冲复用验证通过");
