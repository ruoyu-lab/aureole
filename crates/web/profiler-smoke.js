// 从逐帧分析页运行 playwright-cli run-code。检查真实画布、采样和暂停后选择。
async page => {
    const el = id => page.locator("#" + id);
    const assert = (ok, message) => { if (!ok) throw Error(message); };
    const reports = [];
    for (const [thread, backend] of [["main", "cpu"], ["worker", "cpu"], ["worker", "auto"]]) {
        await el("thread").selectOption(thread);
        await el("backend").selectOption(backend);
        await el("restart").click();
        await page.waitForFunction(() => document.querySelector("#plot i"), null, {timeout: 8000});
        const canvas = page.locator("canvas");
        assert(await canvas.getAttribute("data-thread") === thread, "线程选择未生效");
        const box = await canvas.boundingBox();
        const click = () => canvas.click({position:{x: box.width / 2 - 40, y: box.height / 2 + 56}});
        await click();
        await page.waitForFunction(() => document.querySelectorAll("#plot i").length > 3, null, {timeout: 3000});
        await page.waitForTimeout(350);
        assert(await el("input").innerText() !== "—", "缺少输入记录");
        await el("metric").selectOption("workMs");
        await el("hz").selectOption("165");
        assert((await el("limit").innerText()).includes("6.06"), "帧预算错误");
        await el("metric").selectOption("intervalMs");
        await el("peak").click();
        const count = await el("count").innerText();
        await click();
        await page.waitForTimeout(350);
        assert(await el("count").innerText() === count, "暂停后记录仍在增长");
        assert(await el("pause").innerText() === "继续记录", "没有暂停");
        await el("pause").click();
        await el("clear").click();
        assert(await el("json").isDisabled(), "清空后仍可导出");
        await click();
        await page.waitForFunction(() => document.querySelectorAll("#plot i").length > 3, null, {timeout: 3000});
        await page.waitForTimeout(350);
        reports.push([await el("status").innerText(), await el("count").innerText()]);
    }
    return reports;
}
