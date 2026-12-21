// 主线程和 Worker 使用同一负载及真实画布，各自用所属线程的动画帧回调。
import { start, tiles, journal, journal_motion, journal_mixed } from "./browser.js";
import { loadAssets } from "./assets.js";
import { createGPU } from "./gpu.js";
import { surface } from "./frames.js";

const nextFrame = () => new Promise(resolve => requestAnimationFrame(resolve));

export async function measure(canvas, { large, hardware, scale, feed, motion, workers }, warm) {
    const paced = motion === "deadline";
    const sustained = motion === "sustained" || paced;
    if (sustained) motion = "repaint";
    const font = await loadAssets();
    const gpu = hardware ? await createGPU() : null;
    const frames = [], fences = [];
    let failure, view, draw;
    try {
        if (gpu) {
            gpu.device.addEventListener("uncapturederror", e => failure = e.error);
            gpu.device.lost.then(info => failure = Error(info.message || info.reason));
        }
        view = motion === "mixed" ? journal_mixed(font,1280,800,scale) : motion ? journal_motion(font, 1280, 800, scale, motion === "repaint") :
            feed ? journal(font, 1280, 800, scale) : large ? tiles(1280, 800, scale) : start(font, 1280, 800, scale);
        view.set_profiling(true);
        draw = surface(canvas, gpu, workers);
        const first = { start: performance.now() };
        if (!await draw(view, first)) throw Error("首帧没有输出");
        if (gpu) await gpu.device.queue.onSubmittedWorkDone();
        await nextFrame();
        await draw(view);
        warm();
        let lastTick = await nextFrame();
        let previous = performance.now();
        // 固定真实墙钟的绝对截止点，计入唤醒偏差。仅在独立压力测试下启用。
        const step = 1000 / 165, epoch = previous + 20;
        const clicks = sustained ? Array(600).fill(610) : motion === "mixed" ? Array(24).fill(610) : feed ? Array(16).fill(610) : large ? Array(32).fill(610) : [615, 615, 740, 615, 615, 740];
        for (const x of clicks) {
            const due = epoch + frames.length * step;
            if (paced) {
                const wait = due - performance.now();
                if (wait > 0) await new Promise(resolve => setTimeout(resolve, Math.ceil(wait)));
            }
            const inputStart = performance.now();
            view.pointer("down", x, 456, 0);
            view.pointer("up", x, 456, 0);
            do {
                if (failure) throw failure;
                const t = performance.now();
                const sample = { start: t, at: performance.timeOrigin + t };
                const rendered = await draw(view, sample);
                if (rendered) {
                    if (motion === "repaint") {
                        const finish = performance.now();
                        sample.inputToSubmitMs = finish - inputStart;
                        if (paced) {
                            sample.lateStartMs = inputStart - due;
                            sample.finishMs = finish - due;
                            sample.missed = finish > due + step;
                        }
                    }
                    frames.push(sample);
                    if (gpu) fences.push(gpu.device.queue.onSubmittedWorkDone().then(() => performance.now() - t));
                }
                if (paced) break;
                const tick = await nextFrame();
                const now = performance.now();
                if (rendered) sample.tickMs = tick - lastTick;
                lastTick = tick;
                if (rendered) sample.intervalMs = now - previous;
                previous = now;
            } while (!feed && !large && view.delay() === 0);
        }
        const completed = await Promise.all(fences);
        if (failure) throw failure;
        if (feed && frames.length !== clicks.length) throw Error("列表未逐帧更新");
        if (!frames.length) throw Error("没有可测量的帧");
        return { first, frames, completed };
    } finally {
        draw?.stop?.();
        view?.free();
        gpu?.destroy();
    }
}
