const {test} = require("node:test");
const assert = require("node:assert/strict");
const os = require("node:os");
const path = require("node:path");
const fs = require("node:fs/promises");
const {collect} = require("../src/project");

test("nested dependency graph, cycles, changed buffers and symlinks", async t => {
    const dir = await fs.mkdtemp(path.join(os.tmpdir(),"aureole-preview-"));
    t.after(()=>fs.rm(dir,{recursive:true,force:true}));
    const root = path.join(dir,"work");
    const entry = path.join(root,"page.aur");
    await fs.mkdir(path.join(root,"card"),{recursive:true});
    await fs.writeFile(entry,'import Card from "./card/view.aur"\nCard()');
    await fs.writeFile(path.join(root,"card","view.aur"),'use "./card.aurs"');
    await fs.writeFile(path.join(root,"page.preview.json"),'{"text":"Hello"}');
    const overlay = new Map([[path.join(root,"card","card.aurs"),'@import "./card.aurs"']]);
    const doc = await collect(root, entry, overlay);
    assert.equal(doc.entry,"page.aur");
    assert.equal(Object.keys(doc.files).length,3);
    assert.equal(JSON.parse(doc.state).text,"Hello");
    overlay.set(entry,`// import "./no.aur"
        /* use "./no.aurs" */
        text("import 'other.aur'")`);
    assert.deepEqual(Object.keys((await collect(root,entry,overlay)).files),["page.aur"]);
    overlay.set(entry,'use "../secret.aurs"');
    await assert.rejects(collect(root,entry,overlay),/工作区/);
    if(process.platform!=="win32") {
        await fs.writeFile(path.join(dir,"secret.aurs"),"private");
        await fs.symlink(path.join(dir,"secret.aurs"),path.join(root,"other.aurs"));
        overlay.set(entry,'use "./other.aurs"');
        await assert.rejects(collect(root,entry,overlay),/工作区/);
        overlay.set(path.join(root,"other.aurs"),"unsaved");
        await assert.rejects(collect(root,entry,overlay),/工作区/);
    }
});
