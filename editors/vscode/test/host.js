const assert = require("node:assert/strict");
const vscode = require("vscode");
const fs = require("node:fs");
module.exports.run = async function () {
    const trace = event => fs.appendFileSync(process.env.AUREOLE_TEST_REPORT, JSON.stringify(event)+"\n");
    const root = vscode.workspace.workspaceFolders[0].uri;
    const doc = await vscode.workspace.openTextDocument(vscode.Uri.joinPath(root,"src","main.aur"));
    const editor = await vscode.window.showTextDocument(doc);
    assert.equal(doc.languageId,"aureole");
    const extension = vscode.extensions.getExtension("ruoyu-lab.aureole");
    assert.ok(extension);
    const {client} = await extension.activate();
    trace({trusted:vscode.workspace.isTrusted,activated:!!client});
    assert.ok(client.isRunning());
    const names = await vscode.commands.getCommands();
    for (const id of ["aureole.doctor","aureole.installTools","aureole.newProject"]) assert.ok(names.includes(id));
    const tools = await vscode.commands.executeCommand("aureole.doctor");
    assert.ok(tools.every(tool => tool.ok),JSON.stringify(tools));
    trace({tools:true});
    const symbols = await vscode.commands.executeCommand("vscode.executeDocumentSymbolProvider",doc.uri);
    trace({symbols:symbols?.length});
    assert.ok(symbols.length);
    const panel = await vscode.commands.executeCommand("aureole.preview");
    let events = [];
    const sub = panel.webview.onDidReceiveMessage(msg => { if (msg.type === "status") { trace(msg);events.push(msg); } });
    async function expect(invalid) {
        for(let i=0;i<130;i++) {
            if(events.some(s => s.invalid===invalid)) { events=[];return; }
            await new Promise(done=>setTimeout(done,100));
        }
        throw Error("preview timeout "+JSON.stringify(events));
    }
    try {
        await expect(false);
        await editor.edit(b => b.insert(doc.positionAt(0), "column {\n"));
        await expect(true);
        await editor.edit(b => b.delete(new vscode.Range(doc.positionAt(0),doc.positionAt(9))));
        await expect(false);
        assert.equal(doc.isDirty,true);
        trace({passed:true});
    } finally { sub.dispose();panel.dispose(); }
};
