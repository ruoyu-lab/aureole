// 单窗口嵌入页。验证隐藏容器、缩放后的命中、接管时机和触摸取消。
async page => {
    const url = new URL("surface-test.html", page.url());
    await page.route(url.href, route => route.fulfill({
        contentType:"text/html",
        body:'<style>body{margin:0}canvas{display:none;width:500px;height:360px;transform:scale(.75);transform-origin:top left;touch-action:none}</style><body></body>'
    }));
    await page.goto(url.href);
    const results = [];
    for (const thread of ["main","worker"]) {
        const result = await page.evaluate(async thread => {
            const {mountApp} = await import("./host.js");
            const tick = () => new Promise(resolve => requestAnimationFrame(resolve));
            const wait = async test => {
                const end = performance.now() + 6000;
                while (!test() && performance.now() < end) await tick();
                return !!test();
            };
            const make = () => {
                const target = document.createElement("canvas");
                target.tabIndex = 0;
                document.body.append(target);
                return target;
            };
            const errors = [];
            const mount = canvas => mountApp(canvas, {thread, backend:"cpu", workers:1, onError:e=>errors.push(String(e))});
            const first = make();
            const abandon = mount(first);
            abandon();
            first.style.display = "block";
            await tick();
            if (first.dataset.thread) throw Error("取消挂载后仍启动了宿主");
            first.remove();
            let canvas = make();
            let stop = mount(canvas);
            for(let i=0;i<5;i++) await tick();
            canvas.style.display = "block";
            const ready = () => document.querySelector("canvas").style.cursor;
            const hiddenStart = await wait(() => ready() || errors.length) && !!ready();
            if (!hiddenStart) {
                stop();
                document.querySelector("canvas").remove();
                canvas = make();
                canvas.style.display = "block";
                stop = mount(canvas);
                if (!await wait(ready)) throw Error("挂载超时");
            }
            canvas = document.querySelector("canvas");
            const actual = canvas.dataset.thread;
            const value = n => document.querySelector("[data-aureole-tree]")?.textContent.includes(n+" of 8 books");
            const pointer = (kind, id, x, y) => canvas.dispatchEvent(new PointerEvent("pointer"+kind, {
                pointerId:id, pointerType:"touch", isPrimary:id===10, bubbles:true,
                clientX:x*.75, clientY:y*.75, button:0, buttons:kind==="down" ? 1 : 0
            }));
            pointer("down",10,210,236);
            pointer("cancel",10,210,236);
            pointer("up",10,210,236);
            await tick();
            await tick();
            // 指针捕获被系统收走后，迟到的抬手不能提交，下一次正常点击仍可使用。
            for (const type of ["pointerdown", "lostpointercapture", "pointerup"]) {
                canvas.dispatchEvent(new PointerEvent(type, {
                    pointerId:43, pointerType:"mouse", isPrimary:true, bubbles:true,
                    clientX:158, clientY:177, button:0, buttons:type==="pointerdown" ? 1 : 0
                }));
            }
            await tick(); await tick();
            const cancelled = value(0);
            // 同一页其他区域可以持有第一根手指。第二根手指也必须能单独操作本画布。
            pointer("down",11,210,236);
            pointer("up",11,210,236);
            const touch = await wait(()=>value(1));
            canvas.style.display = "none";
            await tick(); await tick();
            canvas.style.display = "block";
            await tick(); await tick();
            window.releaseTestSurface = stop;
            return {thread,actual,hiddenStart,touch,cancelled,errors};
        }, thread);
        await page.mouse.click(158,177);
        await page.waitForTimeout(350);
        result.scaledClick = await page.evaluate(n => {
            const matches = document.querySelector("[data-aureole-tree]")?.textContent.includes(n+" of 8 books");
            window.releaseTestSurface();
            document.querySelector("canvas").remove();
            return matches;
        }, result.touch ? 2 : 1);
        results.push(result);
    }
    await page.unroute(url.href);
    await page.goto(new URL("./", url).href);
    for (const r of results) {
        if (r.thread !== r.actual || !r.hiddenStart || !r.cancelled || !r.touch || !r.scaledClick || r.errors.length)
            throw Error(JSON.stringify(results));
    }
    return results;
}
