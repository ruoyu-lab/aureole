// 在构建后的浏览器示例目录中运行。服务端不需要提供测试页。
async page => {
    const url = new URL("lifecycle-test.html", page.url());
    await page.route(url.href, route => route.fulfill({ contentType: "text/html",
        body: '<style>body{margin:0}canvas{width:500px;height:360px}</style><canvas tabindex="0"></canvas>' }));
    await page.goto(url.href);
    const result = await page.evaluate(async () => {
        const {mountApp} = await import("./host.js");
        const {loadAssets} = await import("./assets.js");
        const {bindDocument} = await import("./dom.js");
        const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
        const canvas = () => document.querySelector("canvas");
        const stats = {};
        let requests = 0;
        const fetchAsset = window.fetch.bind(window);
        window.fetch = (...args) => {
            if (String(args[0]).includes(".ttf")) requests++;
            return fetchAsset(...args);
        };
        const first = await loadAssets();
        const t = performance.now();
        for (let i = 0; i < 50; i++) {
            if ((await loadAssets()).length !== first.length) throw Error("字体未完整加载");
        }
        stats.assetsMs = +(performance.now() - t).toFixed(3);
        stats.fontRequests = requests;
        // 模拟浏览器冻结或隐藏页面。保留真实 RAF，检查宿主自身是否还在申请绘制。
        let hidden = false;
        Object.defineProperty(document, "hidden", {get: () => hidden, configurable:true});
        function visibility(value) {
            hidden = value;
            document.dispatchEvent(new Event("visibilitychange"));
        }
        const stop = mountApp(canvas(), {thread:"main",backend:"cpu",workers:1});
        for (let i=0; i<150 && !canvas().style.cursor; i++) await frame();
        if (!canvas().style.cursor) throw Error("主线程没有首帧");
        await frame();
        const real = window.requestAnimationFrame;
        const before = canvas().toDataURL();
        let requestsRAF = 0;
        window.requestAnimationFrame = fn => { requestsRAF++; return real(fn); };
        visibility(true);
        for (let i=0; i<16; i++) {
            canvas().dispatchEvent(new PointerEvent("pointermove", {isPrimary:true, clientX:160+i, clientY:170}));
            await new Promise(resolve => real(resolve));
        }
        stats.hiddenDrawRequests = requestsRAF;
        window.requestAnimationFrame = real;
        visibility(false);
        await frame();
        stats.restoredPixels = before === canvas().toDataURL();
        stop();
        const test = document.createElement("canvas");
        canvas().replaceWith(test);
        const inputs = [], abort = new AbortController();
        const bridge = bindDocument(test, (...event) => inputs.push(event),
            (el,type,fn) => el.addEventListener(type,fn,{signal:abort.signal}), () => false);
        const proxy = document.querySelector("textarea");
        proxy.hidden = false;
        proxy.focus();
        // 失焦前入队的复制与迟到的输入不能作用于已经切走或切回的客户端。
        proxy.dispatchEvent(new KeyboardEvent("keydown", {key:"c",ctrlKey:true}));
        proxy.dispatchEvent(new CompositionEvent("compositionstart"));
        proxy.dispatchEvent(new CompositionEvent("compositionupdate", {data:"ni"}));
        window.dispatchEvent(new Event("blur"));
        proxy.dispatchEvent(new CompositionEvent("compositionend", {data:"你"}));
        proxy.dispatchEvent(new InputEvent("beforeinput", {inputType:"insertText",data:"迟到"}));
        proxy.dispatchEvent(new KeyboardEvent("keydown", {key:"x"}));
        proxy.dispatchEvent(new CompositionEvent("compositionstart"));
        window.dispatchEvent(new Event("focus"));
        proxy.dispatchEvent(new CompositionEvent("compositionend", {data:"过期"}));
        await frame();
        stats.staleCommits = inputs.filter(([kind]) => kind === "commit").length;
        stats.staleKeys = inputs.filter(([kind]) => kind === "key" || kind === "copy").length;
        proxy.dispatchEvent(new InputEvent("beforeinput", {inputType:"insertText",data:"恢复"}));
        stats.resumedText = inputs.filter(([kind]) => kind === "commit").map(([,s]) => s);
        abort.abort();
        bridge.dispose();
        // Worker 发出 ready 后卡在首帧。只压缩验证时钟，不延迟真实应用绘制。
        const WorkerClass = window.Worker, timer = window.setTimeout;
        window.Worker = class {
            postMessage(data) {
                if (data.type === "prepare") queueMicrotask(() => this.onmessage({data:{type:"ready",backend:"cpu"}}));
            }
            terminate() {}
        };
        window.setTimeout = (fn, ms, ...args) => timer(fn, ms === 15000 ? 150 : ms, ...args);
        const done = mountApp(test, {thread:"worker",backend:"cpu",workers:1});
        for (let i=0;i<100 && !canvas().style.cursor;i++) await frame();
        stats.startupRecovered = canvas().dataset.thread === "main" && !!canvas().style.cursor;
        done();
        // 首帧之后出错时，页面能选择重新挂载，旧线程的迟到消息不会重置新窗口。
        let releaseAgain, failedWorker, late, replacement;
        const routed = [];
        stats.runtimeErrors = 0;
        window.Worker = class {
            constructor() { failedWorker = this; }
            postMessage(data) {
                if (data.type === "input") routed.push(...data.events);
                if (data.type === "prepare") queueMicrotask(() => this.onmessage?.({data:{type:"ready",backend:"cpu"}}));
                if (data.type === "attach") queueMicrotask(() => this.onmessage?.({data:{type:"cursor",value:"pointer"}}));
            }
            terminate() { stats.terminated = true; }
        };
        const fresh = document.createElement("canvas");
        canvas().replaceWith(fresh);
        const close = mountApp(fresh, {thread:"worker",backend:"cpu",onError(e, target) {
            stats.runtimeErrors++;
            if (target !== canvas() || target === fresh || target.dataset.thread) return;
            replacement = target;
            releaseAgain = mountApp(target, {thread:"main",backend:"cpu",workers:1});
        }});
        await frame();
        fresh.tabIndex = 0;
        fresh.focus();
        routed.length = 0;
        visibility(true);
        visibility(true);
        fresh.dispatchEvent(new KeyboardEvent("keydown", {key:"a"}));
        document.querySelector("textarea").dispatchEvent(new InputEvent("beforeinput", {inputType:"insertText",data:"旧"}));
        const delayed = document.querySelector("textarea");
        delayed.dispatchEvent(new CompositionEvent("compositionstart"));
        visibility(false);
        delayed.dispatchEvent(new CompositionEvent("compositionend", {data:"旧组字"}));
        fresh.dispatchEvent(new KeyboardEvent("keydown", {key:"b"}));
        stats.hiddenInput = routed.filter(([kind]) => ["key","commit","focus"].includes(kind))
            .map(([kind,value]) => [kind,value]);
        late = failedWorker.onmessage;
        failedWorker.onmessageerror();
        late({data:{type:"error",message:"late"}});
        close();
        for (let i=0; i<100 && !replacement?.style.cursor; i++) await frame();
        stats.remounted = !!replacement?.style.cursor && replacement.dataset.thread === "main";
        releaseAgain?.();
        window.Worker = WorkerClass;
        window.setTimeout = timer;
        stats.ghosts = document.querySelectorAll("textarea,[data-aureole-tree]").length;
        return stats;
    });
    await page.unroute(url.href);
    await page.goto(new URL("./", url).href);
    if (JSON.stringify(result.hiddenInput) !== JSON.stringify([["focus",false],["focus",true],["key","b"]]) ||
        result.fontRequests !== 1 || result.hiddenDrawRequests || result.staleCommits || result.staleKeys ||
        JSON.stringify(result.resumedText) !== JSON.stringify(["恢复"]) ||
        result.ghosts || !result.terminated || !result.remounted || result.runtimeErrors !== 1 || !result.startupRecovered || !result.restoredPixels) {
        throw Error(JSON.stringify(result));
    }
    return result;
}
