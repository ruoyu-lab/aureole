const {test} = require("node:test");
const assert = require("node:assert/strict");
const path = require("node:path");
const {validName, localTool, installArgs, diagnose, create} = require("../src/tools");

test("project generator uses a single directory and preserves spaces",async () => {
    for (const name of ["..", "../foo", "-p", "foo/bar", "bad name", "CON", "x;id"]) assert.equal(validName(name),false);
    const root = path.resolve("work space");
    const dest = await create("custom",root,"demo-2",async (cmd,args,options) => {
        assert.equal(cmd,"custom");
        assert.deepEqual(args,["new",path.join(root,"demo-2"),"--registry"]);
        assert.equal(options.cwd,root);
        assert.equal(options.shell,undefined);
    });
    assert.equal(dest,path.join(root,"demo-2"));
});

test("diagnosis distinguishes missing and mismatched executables",async () => {
    const result = await diagnose("cli","lsp","1.2.3", async cmd => {
        if(cmd==="lsp") throw Object.assign(Error(),{code:"ENOENT"});
        return {stdout:cmd+" 1.1.0\n"};
    });
    assert.deepEqual(result.map(r=>r.ok),[true,false,false]);
    assert.equal(result[2].version,"未安装");
    assert.ok(installArgs("1.2.3","dir").includes("=1.2.3"));
    assert.equal(localTool("dir","tool","win32"),path.join("dir","bin","tool.exe"));
});
