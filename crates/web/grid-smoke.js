// 在示例页运行，分别检查主线程和 Worker 送出的表格语义与后续增量。
async page => {
    const results = [];
    for (const thread of ["main", "worker"]) {
        const url = new URL(page.url());
        url.search = "scene=grid&thread=" + thread + "&backend=cpu";
        await page.goto(url.href);
        const grid = page.locator('[role="grid"][aria-label="Stock"]');
        await grid.waitFor({ state: "attached", timeout: 10000 });
        const backend = await page.locator("canvas").getAttribute("data-thread");
        if (thread !== backend) throw Error("未运行目标线程 " + thread);
        const count = await grid.locator('[role="gridcell"]').count();
        if (await grid.getAttribute("aria-rowcount") !== "10001" ||
            await grid.getAttribute("aria-colcount") !== "2" || count < 4 || count >= 200) {
            throw Error("虚拟网格没有报告完整尺寸或挂载过多");
        }
        const sku = grid.locator('[role="columnheader"][aria-label="SKU"]');
        await sku.evaluate(el => el.click());
        await page.waitForFunction(() => !!document.querySelector('[aria-sort="ascending"]'), null, {timeout: 4000});
        await grid.locator('[role="gridcell"][aria-label="A-00002"]').evaluate(el => el.click());
        const active = column => page.waitForFunction(expected => {
            const grid = document.querySelector('[role="grid"]');
            const current = document.getElementById(grid?.getAttribute("aria-activedescendant"));
            return current && grid.contains(current) && current.getAttribute("aria-rowindex") === "3" &&
                current.getAttribute("aria-colindex") === expected && current.getAttribute("aria-selected") === "true";
        }, column, {timeout: 4000});
        await active("1");
        await page.keyboard.press("ArrowRight");
        await active("2");
        results.push({thread, count});
    }
    return results;
}
