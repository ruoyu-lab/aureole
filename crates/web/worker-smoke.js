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
    // 读取合成后的页面。直接复制 Worker 的占位画布可能只读到全透明的旧帧。
    async function progress(min, max) {
        const deadline = Date.now() + 4000;
        // 先核对无障碍树里的阅读数。等待示例的 200 ms 过渡结束再检查合成结果，
        // 避免在过渡期间反复截屏，干扰 Worker 把新帧交给页面。
        const books = Math.round(min * 8 / 252);
        await page.waitForFunction(n => document.querySelector("[data-aureole-tree]")?.textContent.includes(n + " of 8 books"),
            books, {timeout: 4000});
        await page.waitForTimeout(220);
        let count;
        do {
            const png = await page.screenshot();
            count = await page.evaluate(async data => {
                const image = await createImageBitmap(new Blob([new Uint8Array(data)], {type:"image/png"}));
                const copy = document.createElement("canvas");
                copy.width = 500;
                copy.height = 360;
                const ctx = copy.getContext("2d");
                ctx.drawImage(image, 0, 0, 500, 360);
                image.close();
                const bytes = ctx.getImageData(124, 202, 252, 1).data;
                let filled = 0;
                for (let x = 0; x < 252; x++) if (bytes[x*4] < 100) filled++;
                return bytes[3] === 255 ? filled : -1;
            }, Array.from(png));
            if (count >= min && count <= max) return;
            await page.waitForTimeout(32);
        } while (Date.now() < deadline);
        throw Error("进度条像素 " + count + "，预期 " + min + " 到 " + max);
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
    // 真正销毁测试页持有的设备，验证回退后的画面和第二次点击。
    if (actual.backend === "webgpu") {
        await page.addInitScript(() => {
            const request = GPUAdapter.prototype.requestDevice;
            GPUAdapter.prototype.requestDevice = async function(...options) {
                const device = await request.apply(this, options);
                window.testDevice = device;
                return device;
            }
        });
        await page.goto(url + '?thread=main&backend=webgpu');
        await ready('main', 'webgpu');
        await page.mouse.click(210,236);
        await progress(30,33);
        await page.evaluate(() => window.testDevice.destroy());
        await page.waitForFunction(() => document.querySelector('canvas')?.dataset.backend === 'cpu', null, {timeout:5000});
        await progress(30,33);
        await page.mouse.click(210,236);
        await progress(61,64);
        results.push("WebGPU device loss, retained state and CPU input OK");
    }
    return results;
}
