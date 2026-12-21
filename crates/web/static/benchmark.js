import { cadence, csv, download, format, percentile, summarize, stability } from "./metrics.js";
import { spawnWorker } from "./spawn.js";
import { measure } from "./measure.js";

function offscreenTest(canvas, options, warm) {
    return new Promise((resolve, reject) => {
        const worker = spawnWorker();
        function finish(error, values) {
            clearTimeout(timer);
            worker.terminate();
            if (error) reject(error);
            else resolve(values);
        }
        const timer = setTimeout(() => finish(Error("Worker 超时")), ["sustained", "deadline"].includes(options.motion) ? 180000 : 60000);
        worker.onerror = e => finish(Error(e.message || "Worker 不可用"));
        worker.onmessageerror = () => finish(Error("Worker 消息异常"));
        worker.onmessage = ({ data }) => {
            if (data.type === "warm") warm();
            if (data.type === "result") finish(null, data.values);
            if (data.type === "error") finish(Error(data.message));
        };
        try {
            const target = canvas.transferControlToOffscreen();
            worker.postMessage({ type: "measure", canvas: target, options }, [target]);
        } catch (e) {
            finish(e);
        }
    });
}

export function benchmark() {
    const button = document.querySelector("button"), status = document.querySelector("output");
    const selector = document.querySelector("select"), table = document.querySelector("tbody");
    const stage = document.getElementById("stage"), busy = document.getElementById("busy");
    const save = document.querySelector("#json"), sheet = document.querySelector("#csv");
    const journalOnly = document.getElementById("feed");
    const motion = document.getElementById("motion");
    const workers = document.getElementById("workers");
    let report;
    save.onclick = () => download("aureole-benchmark.json", JSON.stringify(report, null, 2), "application/json");
    sheet.onclick = () => {
        const rows = report.runs.filter(r => r.summary).map(r => ({
            ...r.options, policy: r.options.workers, ...r.summary, thread: r.thread, busy: report.busy,
            firstMs: r.first.workMs, firstPath: r.first.path, firstWorkers: r.first.workers, pageP95Ms: r.pageP95Ms, queueMs: r.queueMs,
        }));
        download("aureole-benchmark.csv", csv(rows, Object.keys(rows[0])), "text/csv");
    };
    const slow = document.getElementById("slow");
    function showSlowest(frames, thread, index) {
        const f = frames[index - 1], i = f.lastLane;
        if (i == null) return;
        document.getElementById("tail").hidden = false;
        const row = slow.insertRow();
        for (const value of [thread, index, format(f.lateStartMs), format(f.workMs), format(f.distributionMs), i + 1,
            format(f.laneQueueMs[i]), format(Math.max(0, f.laneMs[i] - f.laneCopyMs[i])),
            format(f.laneCopyMs[i]), format(f.laneReturnMs[i]), format(f.submitMs), format(f.packetBytes / 1024, 1) + " KiB"]) {
            row.insertCell().textContent = value;
        }
    }
    async function sample(large, hardware, offscreen, trial = 0) {
        const options = { workers: hardware ? 1 : workers.value, large, feed: journalOnly.checked || !!motion.value, motion: motion.value, hardware, scale: Number(selector.value) };
        const paced = options.motion === "deadline";
        const labels = [paced ? "定时提交 " + trial : options.motion === "sustained" ? "持续换色" : options.motion === "mixed" ? "混合负载" : options.motion === "fade" ? "全屏淡出" : options.motion === "repaint" ? "全屏换色" : options.feed ? "图文滚动" : large ? "热力图" : "阅读进度", hardware ? "WebGPU" : "CPU", offscreen ? "Worker" : "主线程"];
        status.textContent = labels.join(" · ");
        const canvas = document.createElement("canvas");
        stage.replaceChildren(canvas);
        const ui = [];
        let pending, last, load;
        function tick() {
            const now = performance.now();
            if (last !== undefined) ui.push(now - last);
            last = now;
            pending = requestAnimationFrame(tick);
        }
        function warm() {
            tick();
            if (busy.checked) {
                load = setInterval(() => {
                    const end = performance.now() + 35;
                    while (performance.now() < end) { /* 模拟主线程同步任务 */ }
                }, 100);
            }
        }
        const row = table.insertRow();
        for (const label of labels) row.insertCell().textContent = label;
        const run = { options, thread: offscreen ? "worker" : "main" };
        report.runs.push(run);
        try {
            const test = offscreen ? offscreenTest : measure;
            const { first, frames, completed } = await test(canvas, options, warm);
            const summary = summarize(frames, paced ? 165 : report.hz);
            Object.assign(summary, stability(frames));
            summary.p99Ms = percentile(frames.map(f => f.workMs), .99);
            const ticks = frames.map(f => f.tickMs).filter(Number.isFinite);
            const longest = threshold => {
                let run = 0, max = 0;
                for (const ms of ticks) {
                    run = ms > threshold ? run + 1 : 0;
                    max = Math.max(max, run);
                }
                return max;
            };
            summary.lateTicks = ticks.filter(ms => ms > 1.5 * summary.budgetMs).length;
            summary.longestLateRun = longest(1.5 * summary.budgetMs);
            summary.over120 = frames.filter(f => f.workMs > 1000 / 120).length;
            summary.over165 = frames.filter(f => f.workMs > 1000 / 165).length;
            if (!hardware) {
                summary.workers = Math.max(...frames.map(f => f.workers));
                for (const path of ["single", "patch", "scroll", "bands"]) {
                    summary[path + "Frames"] = frames.filter(f => f.path === path).length;
                }
                const routes = new Set(frames.map(f => f.workers));
                row.cells[1].textContent = routes.size > 1 ? "CPU 1–" + summary.workers :
                    summary.workers > 1 ? "CPU × " + summary.workers : "CPU";
                summary.cacheHits = frames.reduce((sum, f) => sum + f.cacheHits, 0);
                summary.cacheMisses = frames.reduce((sum, f) => sum + f.cacheMisses, 0);
                summary.cacheRepairs = frames.reduce((sum, f) => sum + f.cacheRepairs, 0);
                summary.cacheBytes = Math.max(...frames.map(f => f.cacheBytes));
            }
            Object.assign(run, {
                summary, first, frames, completed, pageIntervals: ui,
                pageP95Ms: percentile(ui, .95), queueMs: percentile(completed),
            });
            if (!hardware) {
                const label = paced ? "第 " + trial + " 轮" : labels[2] + " · " + labels[0];
                showSlowest(frames, label, summary.slowestFrame);
                if (paced && summary.latestFrame !== summary.slowestFrame) {
                    showSlowest(frames, label + " · 最晚提交", summary.latestFrame);
                }
            }
            if (paced) {
                for (const v of [format(first.workMs), format(summary.meanWorkMs), format(summary.p99Ms),
                    format(summary.wakeP99Ms), format(summary.finishP95Ms), format(summary.deadlineP99Ms),
                    format(summary.finishPeakMs), summary.samples, summary.over165, summary.over30Ms, summary.missed, summary.longestOver165]) {
                    row.insertCell().textContent = v;
                }
                return true;
            }
            const detail = options.motion === "sustained";
            const cells = detail
                ? [first.workMs, summary.meanWorkMs, summary.workP95Ms, summary.p99Ms, summary.peakMs]
                : [first.workMs, summary.meanWorkMs, summary.workMs, summary.workP95Ms,
                    run.queueMs, summary.intervalMs, run.pageP95Ms];
            const metrics = cells.map(v => format(v));
            metrics.push(format(summary.fps, 1), summary.samples);
            if (detail) {
                metrics.push(summary.over120, summary.over165, summary.over30Ms, summary.lateTicks, summary.longestLateRun);
            } else {
                metrics.push(summary.overBudget, summary.longIntervals,
                    hardware ? "—" : [summary.patchFrames, summary.scrollFrames, summary.singleFrames, summary.bandsFrames].join(" / "));
            }
            metrics.push(hardware ? "—" : [summary.cacheHits, summary.cacheRepairs,
                summary.cacheMisses - summary.cacheRepairs].join(" / "));
            for (const value of metrics) {
                row.insertCell().textContent = value;
            }
            return true;
        } catch (e) {
            const cell = row.insertCell();
            run.error = String(e);
            cell.colSpan = document.querySelector("thead tr").cells.length - 3;
            cell.textContent = String(e);
            return false;
        } finally {
            clearInterval(load);
            cancelAnimationFrame(pending);
            stage.replaceChildren();
        }
    }
    motion.onchange = () => {
        if (motion.value) journalOnly.checked = false;
        journalOnly.disabled = !!motion.value;
    };
    const head = document.querySelector("thead tr"), normal = head.innerHTML;
    button.onclick = async () => {
        slow.replaceChildren();
        document.getElementById("tail").hidden = true;
        const paced = motion.value === "deadline";
        if (paced || motion.value === "sustained") {
            head.replaceChildren();
            const columns = paced ? ["165 Hz", "后端", "线程", "首帧", "平均绘制", "绘制 P99", "唤醒 P99",
                "总计 P95", "总计 P99", "峰值", "样本", "绘制超时", "绘制超 30 ms", "错过截止", "最长连续"] : ["场景", "后端", "线程", "首帧", "平均绘制", "P95", "P99", "峰值", "循环 FPS",
                "样本", "超 8.33 ms", "超 6.06 ms", "超 30 ms", "长回调", "最长连续", "命中 / 修补 / 重建"];
            for (const label of columns) {
                const th = document.createElement("th");
                th.textContent = label;
                head.append(th);
            }
        } else {
            head.innerHTML = normal;
        }
        save.disabled = sheet.disabled = button.disabled = selector.disabled = workers.disabled = busy.disabled = motion.disabled = journalOnly.disabled = true;
        table.replaceChildren();
        let failures = 0;
        try {
            status.textContent = "正在测量回调频率";
            const hz = await cadence();
            report = { version: 1, hz, busy: busy.checked, runs: [] };
            document.getElementById("budget").textContent = paced ? "页面 " + hz + " Hz · 提交预算 6.06 ms" : hz + " Hz · " + format(1000 / hz) + " ms";
            if (paced) {
                for (let trial = 1; trial <= 3; trial++) {
                    if (!await sample(false, false, true, trial)) failures++;
                }
            } else for (const large of journalOnly.checked || motion.value ? [false] : [false, true]) {
                for (const hardware of [false, true]) {
                    for (const offscreen of [false, true]) {
                        if (!await sample(large, hardware, offscreen)) failures++;
                    }
                }
            }
            save.disabled = false;
            sheet.disabled = failures === report.runs.length;
            status.textContent = failures ? "完成，" + failures + " 项不可用" : "完成";
        } finally {
            button.disabled = selector.disabled = workers.disabled = busy.disabled = motion.disabled = false;
            journalOnly.disabled = !!motion.value;
        }
    };
    button.disabled = false;
    status.textContent = "就绪";
}
