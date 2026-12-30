// Playwright 的移动设备上下文会按平台派发真实触控序列和后续的鼠标事件。
async page => {
    const results = [];
    await page.setViewportSize({width:500, height:360});
    for (const thread of ["main", "worker"]) {
        const url = new URL(page.url());
        url.search = "thread=" + thread + "&backend=cpu";
        await page.goto(url.href);
        await page.waitForFunction(() => document.querySelector("canvas")?.style.cursor);
        const surface = await page.locator("canvas").evaluate(c => ({
            thread:c.dataset.thread, scale:devicePixelRatio, pixels:c.width, layout:c.clientWidth
        }));
        if (surface.thread !== thread || surface.pixels !== Math.round(surface.scale * surface.layout)) {
            throw Error(JSON.stringify(surface));
        }
        for (let count=1;count<=3;count++) {
            await page.touchscreen.tap(210,236);
            await page.waitForFunction(n => document.querySelector("[data-aureole-tree]")?.textContent.includes(n+" of 8 books"),
                count, {timeout:4000});
        }
        await page.touchscreen.tap(348,236);
        await page.waitForFunction(() => document.querySelector("[data-aureole-tree]")?.textContent.includes("0 of 8 books"),
            null, {timeout:4000});
        results.push(surface);
    }
    return results;
}
