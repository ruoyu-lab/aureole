// 在同一静态服务器的 base/ 和 next/ 下放两份产物。用相同的日记列表测量实际提交。
// 每次使用独立画布。共享同一页面、时钟、显示尺寸和浏览器进程。
async page => {
    const url = new URL("../measure-test.html", page.url());
    await page.route(url.href, route => route.fulfill({contentType:"text/html", body:"<body></body>"}));
    await page.goto(url.href);
    return page.evaluate(async () => {
        const sets = await Promise.all([import("./base/measure.js"), import("./next/measure.js")]);
        const runs = [];
        for (const hardware of [false, true]) {
            for (let round = -1; round < 8; round++) {
                for (const index of (round % 2 ? [1, 0] : [0, 1])) {
                    const canvas = document.createElement("canvas");
                    document.body.append(canvas);
                    try {
                        const {frames} = await sets[index].measure(canvas, {
                            feed:true, hardware, scale:1, workers:1,
                        }, () => {});
                        if (round >= 0) runs.push({
                            round, hardware, version:index ? "next" : "base",
                            ms:frames.map(s => +s.workMs.toFixed(3)),
                        });
                    } finally {
                        canvas.remove();
                    }
                }
            }
        }
        return runs;
    });
}
