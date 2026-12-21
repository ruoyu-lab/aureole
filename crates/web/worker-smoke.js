// 用 playwright-cli 在构建后的示例首页运行。见教程 37。
async page => {
    const url = new URL(page.url());
    url.search = "";
    const results = [];
    const check = (ok, what) => { if (!ok) throw Error(what); };
    const ready = async (thread, backend) => {
        await page.waitForFunction(() => document.querySelector("canvas").style.cursor !== "", null, {timeout: 10000});
        const actual = await page.locator("canvas").evaluate(c => ({...c.dataset}));
        check(actual.thread === thread && (!backend || actual.backend === backend), JSON.stringify(actual));
        return actual;
    };
    await page.setViewportSize({width: 500, height: 360});
    // 在屏幕上的占位画布读回像素，只在校验中使用。
    async function progress(min, max) {
        await page.waitForFunction(([min, max]) => {
            const canvas = document.querySelector("canvas");
            const copy = document.createElement("canvas");
            copy.width = 500;
            copy.height = 360;
            const ctx = copy.getContext("2d");
            ctx.drawImage(canvas, 0, 0, 500, 360);
            const bytes = ctx.getImageData(124, 202, 252, 1).data;
            let filled = 0;
            for (let x = 0; x < 252; x++) if (bytes[x*4] < 100) filled++;
            return filled >= min && filled <= max && bytes[3] === 255;
        }, [min, max], {timeout: 4000});
    }
    for (const thread of ["main", "worker"]) {
        await page.goto(url + "?backend=cpu&thread=" + thread);
        await ready(thread, "cpu");
        await progress(0, 0);
        await page.mouse.click(210, 236);
        await progress(30, 33);
        await page.keyboard.press("Enter");
        await progress(61, 64);
        await page.mouse.click(348, 236);
        await progress(0, 0);
        await page.setViewportSize({width: 540, height: 390});
        await page.waitForFunction(() => {
            const c = document.querySelector("canvas");
            return c.width === Math.round(540 * devicePixelRatio) && c.height === Math.round(390 * devicePixelRatio);
        });
        await page.setViewportSize({width: 500, height: 360});
        results.push(thread + " CPU input, pixels and resize OK");
    }
    await page.goto(url.href);
    const actual = await ready("worker");
    await page.mouse.click(210, 236);
    await progress(30, 33);
    results.push("auto " + actual.backend + " input and pixels OK");
    // 初始化失败必须在主线程重新挂载，且不能遗留半接管的画布。
    await page.addInitScript(() => {
        if (location.search.includes("deny-worker")) {
            window.Worker = class { constructor() { throw Error("Blocked by test"); } };
        }
    });
    await page.goto(url + "?backend=cpu&deny-worker");
    await ready("main", "cpu");
    await page.mouse.click(210, 236);
    await progress(30, 33);
    results.push("worker fallback OK");
    return results;
}
