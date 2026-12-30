const vscode = require("vscode");
const path = require("node:path");
const fs = require("node:fs/promises");
const { LanguageClient } = require("vscode-languageclient/node");
const { collect } = require("./project");
const tools = require("./tools");
let client;
let localRoot;
async function tool(name) {
    const custom = config().get(name === "aureole-lsp" ? "serverPath" : "cliPath");
    if (custom && custom !== name) return custom;
    const installed = tools.localTool(localRoot,name);
    try { await fs.access(installed); return installed; } catch { return name; }
}

const config = () => vscode.workspace.getConfiguration("aureole");
async function start(watch) {
    if (client) await client.stop();
    const server = { command: await tool("aureole-lsp"), args: ["--stdio"] };
    client = new LanguageClient("aureole-lsp", "Aureole", server, {
        documentSelector: ["aureole", "aureole-style"].map(language => ({ language, scheme:"file" })),
        synchronize: { fileEvents: watch }
    });
    try { await client.start(); }
    catch (error) { vscode.window.showWarningMessage("Aureole 语言服务器未启动。请安装 aureole-lsp 或设置 aureole.serverPath。"+error.message); }
}

function documentPath() {
    const document = vscode.window.activeTextEditor?.document;
    if (!document || document.uri.scheme !== "file") throw Error("请先打开一个本地视图或样式文件");
    return document.uri.fsPath;
}

async function projectRoot() {
    let dir = path.dirname(documentPath());
    for (;;) {
        try { await fs.access(path.join(dir, "Cargo.toml")); return dir; }
        catch { if (path.dirname(dir) === dir) throw Error("没有找到应用的 Cargo.toml"); }
        dir = path.dirname(dir);
    }
}

async function preview(context) {
    const file = documentPath();
    const root = vscode.workspace.getWorkspaceFolder(vscode.Uri.file(file))?.uri.fsPath || path.dirname(file);
    const entry = file.replace(/\.aurs$/, ".aur");
    if (!entry.endsWith(".aur")) throw Error("请打开 .aur 或对应的 .aurs");
    const folder = vscode.Uri.joinPath(context.extensionUri,"dist","web");
    const panel = vscode.window.createWebviewPanel("aureole.preview", "Aureole · "+path.basename(entry),
        { viewColumn: vscode.ViewColumn.Beside, preserveFocus: true },
        { enableScripts:true, localResourceRoots:[folder], retainContextWhenHidden:true });
    const web = panel.webview;
    const base = web.asWebviewUri(folder).toString()+"/";
    const subs = [];
    let timer, revision = 0, sources = new Map(), closed = false;
    panel.onDidDispose(() => {
        closed = true;
        clearTimeout(timer);
        for (const sub of subs) sub.dispose();
    });
    async function send() {
        const id = ++revision;
        const open = new Map(vscode.workspace.textDocuments.filter(d =>
            d.uri.scheme==="file" && d.isDirty && /\.(aurs?|preview\.json)$/.test(d.fileName))
            .map(d=>[d.uri.fsPath,d.getText()]));
        try {
            const next = await collect(root,entry,open);
            if (id !== revision || closed) return;
            sources = next.sources;
            await web.postMessage({type:"preview",entry:next.entry,state:next.state,files:next.files});
        } catch (error) {
            if (!closed && id === revision) await web.postMessage({type:"error",message:error.message});
        }
    }
    const schedule = () => {
        ++revision;
        clearTimeout(timer);
        timer = setTimeout(send,120);
    };
    const watcher = vscode.workspace.createFileSystemWatcher(new vscode.RelativePattern(root, "**/*.{aur,aurs,preview.json}"));
    subs.push(watcher,watcher.onDidChange(schedule),watcher.onDidCreate(schedule),watcher.onDidDelete(schedule),
        vscode.workspace.onDidChangeTextDocument(e => {
            if (/\.(aurs?|preview\.json)$/.test(e.document.fileName)) schedule();
        }),
        vscode.workspace.onDidCloseTextDocument(doc => { if (/\.(aurs?|preview\.json)$/.test(doc.fileName)) schedule(); }),
        web.onDidReceiveMessage(async msg => {
            if (msg.type === "status") {
                panel.title = (msg.invalid ? "⚠ " : "") + "Aureole · " + path.basename(entry);
                return;
            }
            if (msg.type === "fontError") {
                vscode.window.showWarningMessage("Aureole 无法载入预览字体，"+msg.message);
                return;
            }
            if (msg.type === "ready") {
                const font = config().get("previewFont");
                if (font) {
                    try {
                        if (!path.isAbsolute(font) || !/\.(ttf|ttc|otf)$/i.test(font) || (await fs.stat(font)).size>64*1024*1024) throw Error("请选择小于 64 MiB 的本机字体");
                        const bytes = await fs.readFile(font);
                        await web.postMessage({type:"font", bytes:bytes.buffer.slice(bytes.byteOffset,bytes.byteOffset+bytes.length)});
                    } catch (error) { vscode.window.showWarningMessage(error.message); }
                }
                return send();
            }
            if (msg.type !== "reveal" || !Number.isSafeInteger(msg.start) || !Number.isSafeInteger(msg.end)) return;
            const target = sources.get(msg.file);
            if (!target?.endsWith(".aur")) return;
            const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(target));
            const editor = await vscode.window.showTextDocument(doc, {viewColumn:vscode.ViewColumn.One,preview:false});
            editor.selection = new vscode.Selection(doc.positionAt(msg.start), doc.positionAt(msg.end));
            editor.revealRange(editor.selection,vscode.TextEditorRevealType.InCenterIfOutsideViewport);
        })
    );
    web.html = `<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">
        <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src ${web.cspSource} 'wasm-unsafe-eval'; style-src ${web.cspSource} 'unsafe-inline'; connect-src ${web.cspSource};">
        <base href="${base}"><link rel="stylesheet" href="editor.css"></head>
        <body><header><span id="status" role="status">载入预览…</span><button id="theme">切换外观</button><button id="reset">重置</button></header>
        <pre role="alert" hidden></pre><main><canvas tabindex="0" aria-label="Aureole 预览"></canvas></main>
        <footer>Alt + 点击定位源码 · 初始值与动作来自同名 .preview.json</footer>
        <script type="module" src="editor.js"></script></body></html>`;
    return panel;
}

async function activate(context) {
    const version = context.extension.packageJSON.version;
    localRoot = path.join(context.globalStorageUri.fsPath,"tools",version);
    const watch = vscode.workspace.createFileSystemWatcher("**/*.{aur,aurs}");
    context.subscriptions.push(watch);
    const command = (key, fn) => context.subscriptions.push(vscode.commands.registerCommand("aureole."+key, async () => {
        if (!vscode.workspace.isTrusted) throw Error("仅在受信任的工作区启用");
        try { return await fn(); } catch(error) { vscode.window.showErrorMessage(error.message); }
    }));
    command("doctor", async () => {
        const report = await tools.diagnose(await tool("cargo-aureole"), await tool("aureole-lsp"), version);
        const summary = report.map(item => item.tool+" "+item.version).join(" · ");
        if (report.every(item => item.ok)) vscode.window.showInformationMessage(summary);
        else vscode.window.showWarningMessage(summary+"。扩展版本 "+version,"安装匹配的开发工具").then(choice => {
            if (choice) return vscode.commands.executeCommand("aureole.installTools");
        });
        return report;
    });
    command("installTools", async () => {
        await fs.mkdir(localRoot,{recursive:true});
        await vscode.window.withProgress({location:vscode.ProgressLocation.Notification, title:"安装 Aureole "+version}, () =>
            tools.run("cargo", tools.installArgs(version,localRoot), {cwd:localRoot,windowsHide:true,maxBuffer:8*1024*1024}));
        await start(watch);
        vscode.window.showInformationMessage("已安装 Aureole CLI 和语言服务器。自定义路径设置优先。");
    });
    command("newProject", async () => {
        const parent = await vscode.window.showOpenDialog({canSelectFolders:true,canSelectFiles:false,canSelectMany:false,openLabel:"选择项目父目录"});
        if (!parent) return;
        if (parent[0].scheme !== "file") throw Error("需要本地目录");
        const name = await vscode.window.showInputBox({prompt:"项目名称",validateInput: s => tools.validName(s) ? undefined : "请用字母开头，仅限字母、数字、短横线和下划线"});
        if (!name) return;
        const dest = await tools.create(await tool("cargo-aureole"), parent[0].fsPath, name);
        await vscode.commands.executeCommand("vscode.openFolder",vscode.Uri.file(dest),true);
    });
    command("preview", () => preview(context));
    command("restartServer", () => start(watch));
    for (const [key, verb] of [["check","check"],["develop","dev"]]) command(key, async () => {
        const cwd = await projectRoot();
        const task = new vscode.Task({type:"aureole",verb},vscode.TaskScope.Workspace,verb,"Aureole",
            new vscode.ProcessExecution(await tool("cargo-aureole"),[verb],{cwd}),"$rustc");
        await vscode.tasks.executeTask(task);
    });
    if (vscode.workspace.isTrusted) await start(watch);
    return { get client() { return client; } };
}
module.exports = { activate, deactivate: () => client?.stop() };
