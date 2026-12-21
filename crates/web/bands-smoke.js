// 在逐帧分析页用 playwright-cli run-code 验证两种宿主、尺寸切换与子线程失败回退。
async page => {
    const url = new URL(page.url());
    const results = [];
    await page.setViewportSize({width:1200,height:920});
    async function show(thread, blocked) {
        url.search = "?scene=fade&backend=cpu&workers=2&thread="+thread+(blocked?"&blocked=1":"");
        await page.goto(url.href);
        await page.waitForFunction(() => document.querySelector("#plot i"), null, {timeout: 12000});
        const status = await page.locator("#status").innerText();
        if (status.includes("CPU × 2") === blocked) throw Error(status);
        const canvas = page.locator("canvas");
        if (await canvas.getAttribute("data-thread") !== thread) throw Error(status);
        const before = await page.locator("#count").innerText();
        await canvas.click({position:{x:210,y:185}});
        await page.waitForFunction(old => document.querySelector("#count").innerText !== old, before);
        await page.setViewportSize({width:720,height:900});
        await page.waitForFunction(() => {
            const c = document.querySelector("canvas");
            return c.width === Math.round(c.clientWidth*devicePixelRatio);
        });
        results.push(status);
        await page.setViewportSize({width:1200,height:920});
    }
    await show("worker", false);
    await show("main", false);
    await page.addInitScript(() => {
        if (location.search.includes("blocked")) {
            window.Worker = class { constructor() { throw Error("Blocked by test"); } };
        }
    });
    await show("main", true);
    return results;
}
