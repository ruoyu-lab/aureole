const path = require("node:path");
const {execFile} = require("node:child_process");
const run = require("node:util").promisify(execFile);

function validName(name) {
    return /^[A-Za-z][A-Za-z0-9_-]*$/.test(name) && !/^(con|prn|aux|nul|com[1-9]|lpt[1-9])$/i.test(name);
}

function localTool(root, tool, platform=process.platform) {
    return path.join(root, "bin", tool + (platform === "win32" ? ".exe" : ""));
}

function installArgs(version, root) {
    return ["install", "aureole-cli", "aureole-lsp", "--version", "="+version, "--locked", "--root", root];
}

async function diagnose(cli, server, expected, execute=run) {
    return Promise.all([["cargo", "cargo"], ["cargo-aureole",cli], ["aureole-lsp",server]].map(async ([tool,command]) => {
        try {
            const {stdout} = await execute(command, ["--version"], {timeout:8000,windowsHide:true});
            const version = stdout.trim().split(/\s+/)[1];
            return {tool, version, ok: !!version && (tool === "cargo" || version === expected)};
        } catch (error) {
            return {tool, version: error.code === "ENOENT" ? "未安装" : "启动失败", ok:false};
        }
    }));
}

async function create(cli, root, name, execute=run) {
    if (!validName(name)) throw Error("项目名称必须以字母开头，只能包含字母、数字、下划线和短横线");
    const dest = path.join(root, name);
    await execute(cli, ["new", dest, "--registry"], {cwd:root,timeout:30000,windowsHide:true});
    return dest;
}

module.exports = {validName, localTool, installArgs, diagnose, create, run};
