// 用构建后的示例首页运行。剪贴板事件使用局部数据对象，不改系统剪贴板。
async page => {
    const results = [];
    await page.setViewportSize({width: 540, height: 380});
    for (const thread of ["main", "worker"]) {
        const url = new URL(page.url());
        url.search = "scene=editing&backend=cpu&thread=" + thread;
        await page.goto(url.href);
        const tree = page.locator("[data-aureole-tree]");
        const value = expected => page.waitForFunction(s =>
            document.querySelector("[data-aureole-tree]")?.textContent.includes("Value: " + s), expected, {timeout: 5000});
        await page.waitForFunction(() => !!document.querySelector('[aria-label="Title"]'), null, {timeout: 10000});
        const actual = await page.locator("canvas").getAttribute("data-thread");
        if (thread === "worker" && actual !== thread) {
            results.push({thread, actual, fallback:true});
            continue;
        }
        if (thread !== actual) throw Error("unexpected thread " + actual);
        await page.mouse.click(62, 37);
        await page.waitForFunction(() => document.activeElement?.tagName === "TEXTAREA");
        if (await page.getByRole("textbox",{name:"Title"}).count() !== 1) throw Error("duplicate accessible input");
        await page.keyboard.press("a");
        await value("a");
        const compose = async (data, finish) => page.evaluate(({data,finish}) => {
            const field = document.activeElement;
            for (const type of ["compositionstart","compositionupdate","compositionend"]) {
                field.dispatchEvent(new CompositionEvent(type,{data:type==="compositionend"?finish:data,bubbles:true}));
            }
        },{data,finish});
        await page.evaluate(() => {
            const field = document.activeElement;
            for (const type of ["compositionstart","compositionupdate"]) {
                field.dispatchEvent(new CompositionEvent(type,{data:"ni",bubbles:true}));
            }
        });
        await page.waitForTimeout(80);
        if ((await tree.textContent()).includes("Value: ani")) throw Error("preedit committed early");
        await page.evaluate(()=>document.activeElement.dispatchEvent(new CompositionEvent("compositionend",{data:"你",bubbles:true})));
        await value("a你");
        await compose("cancel","");
        await page.keyboard.press("b");
        await value("a你b");
        const clip = (kind,text) => page.evaluate(({kind,text})=>{
            const event = new Event(kind, {bubbles:true,cancelable:true});
            Object.defineProperty(event,"clipboardData",{value:{
                getData: type => type==="text/plain" ? text : "",
                setData: (type,v) => { if (type==="text/plain") text=v; }
            }});
            document.activeElement.dispatchEvent(event);
            return {text,handled:event.defaultPrevented};
        },{kind,text});
        await clip("paste","🙂");
        await value("a你b🙂");
        await page.keyboard.press("Control+a");
        await page.waitForTimeout(120);
        const copy = await clip("copy","");
        if (copy.text !== "a你b🙂" || !copy.handled) throw Error("copy: "+JSON.stringify(copy));
        const cut = await clip("cut","");
        if (cut.text !== copy.text || !cut.handled) throw Error("cut");
        await page.waitForFunction(()=>!document.querySelector("[data-aureole-tree]").textContent.includes("a你b"));
        await page.mouse.click(60, 87);
        await page.waitForFunction(()=>document.activeElement?.getAttribute("aria-label")==="Password");
        await page.keyboard.type("hidden42");
        await page.keyboard.press("Control+a");
        await page.waitForTimeout(140);
        if ((await clip("copy","")).text || (await tree.textContent()).includes("hidden42")) throw Error("password exposure");
        await tree.getByRole("checkbox").evaluate(el=>el.click());
        await page.waitForFunction(()=>document.querySelector('[role="checkbox"]')?.getAttribute("aria-checked")==="true");
        await page.mouse.click(50,32);
        await page.waitForFunction(()=>document.activeElement?.getAttribute("aria-label")==="Title");
        await page.keyboard.type("clear");
        await value("clear");
        await tree.getByRole("button",{name:"Clear"}).evaluate(el=>el.click());
        await page.waitForFunction(()=>!document.querySelector("[data-aureole-tree]").textContent.includes("clear"));
        results.push({thread, actual, passed:true});
    }
    return results;
}
