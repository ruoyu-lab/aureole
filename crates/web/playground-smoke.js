// 构建 playground.sh 后，在组件站执行。使用独立会话以免影响个人草稿。
async page => {
    const q = selector => page.locator(selector);
    const wait = text => page.waitForFunction(t => document.querySelector("[data-aureole-tree]")?.textContent.includes(t),text,{timeout:5000});
    await page.setViewportSize({width:1376,height:868});
    // 保留单文件入口和站点的部署子目录，只清除当前示例。
    const entry = new URL(page.url());
    entry.hash = "";
    await page.goto(entry.href);
    await wait("Pressed 0 times");
    const button = async () => {
        const r = await q("canvas").boundingBox();
        await page.mouse.click(r.x+r.width/2,r.y+r.height/2-15);
    };
    await button();
    await wait("Pressed 1 times");
    const source = await q("#code").inputValue();
    await q("#code").fill("column {");
    await q(".problem").waitFor({state:"visible", timeout:3000});
    await wait("Pressed 1 times");
    const moved = "// 中文 😃\n\n"+source.replace("Pressed","Total");
    await q("#code").fill(moved);
    await wait("Total 1 times");
    // 只改注释和空行，控件不变，源码范围仍应刷新。
    await q("#code").fill("// 位置调整\n"+moved);
    await q("#code").press("Control+Enter");
    await button();
    await wait("Total 2 times");
    await page.keyboard.down("Alt");
    try { await button(); } finally { await page.keyboard.up("Alt"); }
    await page.waitForFunction(() => {
        const code = document.getElementById("code");
        return code.value.slice(code.selectionStart,code.selectionEnd).startsWith("button.primary");
    },null,{timeout:5000});
    await q('[aria-label="caption"]').fill("提交订单");
    await wait("提交订单");
    await q("#theme").click();
    await page.waitForFunction(()=>document.querySelector("#theme").getAttribute("aria-pressed")==="true");
    await q("#theme").click();
    page.on("dialog", d => d.accept());
    await q("#fork").click();
    await page.waitForURL(/#play$/);
    await page.reload();
    await wait("提交订单");
    const ids = await q("#items button").evaluateAll(nodes => nodes.map(n=>n.dataset.kind));
    for (const id of ids) {
        await q('#items [data-kind="'+id+'"]').click();
        await page.waitForFunction(expected => document.getElementById("tag").textContent===expected &&
            document.querySelector(".problem").hidden && document.querySelector("[data-aureole-tree]")?.childElementCount, id,{timeout:5000});
    }
    await q('[data-kind="number_field"]').click();
    await wait("Seats: 4");
    const step = async (x, y, expected) => {
        const r = await q("canvas").boundingBox();
        await page.mouse.click(r.x+r.width/2+x,r.y+r.height/2-15+y);
        await wait("Seats: "+expected);
    };
    // 168 宽、30 高，右侧 28 宽的区域等分为上下两个按钮。
    await step(69,-7,5);
    await step(69,7,4);
    const number = await q("#code").inputValue();
    await q("#code").fill(number.replace("number_field(", "number_field.sides("));
    await q("#code").press("Control+Enter");
    // 画布在下一帧应用新的命中位置。
    await page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))));
    await step(-69,0,3);
    await step(69,0,4);
    // 扩宽后的末段应填满余宽。点击最右侧，再用方向键从最后一段回到第一段。
    await q('[data-kind="segmented"]').click();
    await wait("View: Month");
    const code = await q("#code").inputValue();
    await q("#code").fill(code.replace("])", "], width: 300)").replace("View:", "Wide:"));
    await q("#code").press("Control+Enter");
    await wait("Wide: Month");
    const bar = await q("canvas").boundingBox();
    const hitSegment = async dx => page.mouse.click(bar.x+bar.width/2+dx,bar.y+bar.height/2-15);
    await hitSegment(-143);
    await wait("Wide: Day");
    await hitSegment(143);
    await wait("Wide: Month");
    await page.keyboard.press("ArrowRight");
    await wait("Wide: Day");
    await page.setViewportSize({width:375,height:740});
    await q("#menu").click();
    await q("#search").fill("switch");
    await q('[data-kind="switch"]').click();
    await wait("Sync is on");
    if (await page.evaluate(()=>document.documentElement.scrollWidth > innerWidth)) throw Error("页面横向溢出");
    return { samples:ids.length, recovered:true, sourceLocation:true, numberField:true, segmented:true, mobile:true };
}
