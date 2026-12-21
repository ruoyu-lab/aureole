// 最近秩分位数。没有样本时保留空值，避免把静止误报成 0 FPS。
export function percentile(values, p = .5) {
    if (!values.length) return null;
    return values.slice().sort((a, b) => a - b)[Math.max(0, Math.ceil(values.length * p) - 1)];
}

export function summarize(frames, hz) {
    const budgetMs = 1000 / hz;
    const values = key => frames.map(f => f[key]).filter(Number.isFinite);
    const intervals = values("intervalMs").filter(t => t > 0);
    const work = values("workMs");
    const total = intervals.reduce((a, b) => a + b, 0);
    const peak = frames.reduce((a, b) => !a || b.workMs > a.workMs ? b : a, null);
    return {
        hz, budgetMs, samples: frames.length, intervals: intervals.length,
        fps: total ? intervals.length * 1000 / total : null,
        intervalMs: percentile(intervals), intervalP95Ms: percentile(intervals, .95),
        meanWorkMs: work.length ? work.reduce((a,b) => a+b, 0) / work.length : null,
        workMs: percentile(work), workP95Ms: percentile(work, .95), peakMs: peak?.workMs ?? null,
        inputP95Ms: percentile(values("inputMs"), .95),
        overBudget: work.filter(t => t > budgetMs).length,
        longIntervals: intervals.filter(t => t > budgetMs * 1.5).length,
        layoutFrames: frames.filter(f => f.layout).length,
        paintFrames: frames.filter(f => f.paint).length,
        bytes: frames.reduce((n, f) => n + f.bytes, 0),
    };
}

// 测量前台回调节奏，不能由繁忙时的绘制速度反推目标刷新率。
export async function cadence() {
    const samples = [];
    let last = await new Promise(requestAnimationFrame);
    while (samples.length < 24) {
        const next = await new Promise(requestAnimationFrame);
        if (next > last) samples.push(next - last);
        last = next;
    }
    return Math.round(1000 / percentile(samples));
}

export function format(value, digits = 2) {
    return Number.isFinite(value) ? value.toFixed(digits) : "—";
}

export function download(name, text, type) {
    const link = document.createElement("a");
    link.href = URL.createObjectURL(new Blob([text], { type }));
    link.download = name;
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
}

// 表头由调用方指定。只导出度量值和预定义的后端、线程、场景名。
export function csv(rows, fields) {
    const encode = value => '"' + String(value ?? "").replaceAll('"', '""') + '"';
    const lines = rows.map(row => fields.map(key => encode(row[key])).join(","));
    return "\ufeff" + [fields.join(","), ...lines].join("\r\n") + "\r\n";
}

// 用原始时间判断超时，不根据显示时的舍入数值作决定。
export function stability(frames) {
    const paced = frames[0]?.finishMs != null;
    const work = frames.map(f => f.workMs);
    const values = paced ? frames.map(f => f.finishMs) : work;
    const peak = series => series.reduce((a, v, i) => v > series[a] ? i : a, 0);
    let streak = 0, longest = 0;
    for (const f of frames) {
        const late = paced ? f.missed : f.workMs > 1000 / 165;
        streak = late ? streak + 1 : 0;
        longest = Math.max(longest, streak);
    }
    const result = {
        slowestFrame: work.length ? peak(work) + 1 : null,
        over30Ms: work.filter(v => v > 30).length,
        longestOver165: longest,
    };
    if (paced) Object.assign(result, {
        targetHz: 165,
        wakeP99Ms: percentile(frames.map(f => f.lateStartMs), .99),
        finishP95Ms: percentile(values, .95),
        deadlineP99Ms: percentile(values, .99),
        finishPeakMs: values[peak(values)],
        latestFrame: peak(values) + 1,
        missed: frames.filter(f => f.missed).length,
    });
    return result;
}
