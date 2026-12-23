const path = require("node:path");
const fs = require("node:fs/promises");

function relative(root, file) {
    const rel = path.relative(root, file);
    if (!rel || rel === ".." || rel.startsWith(".." + path.sep) || path.isAbsolute(rel)) {
        throw Error("预览依赖必须在工作区内");
    }
    return rel.split(path.sep).join("/");
}

// 每次请求从入口重建小型依赖图。只读视图引用的相对路径，优先使用编辑器尚未保存的缓冲区。
async function collect(root, entry, open = new Map()) {
    const real = await fs.realpath(root);
    const files = Object.create(null);
    const sources = new Map();
    let total = 0;
    async function read(file) {
        const key = relative(root, file);
        let text = open.get(file);
        let target;
        try { target = await fs.realpath(file); }
        catch (error) {
            if (error.code !== "ENOENT" || text === undefined) throw error;
            // 未保存的新文件也可能位于指向工作区外部的软链接目录。
            target = path.join(await fs.realpath(path.dirname(file)),path.basename(file));
        }
        relative(real, target);
        if (text === undefined) {
            const info = await fs.stat(target);
            if (!info.isFile() || info.size > 512 * 1024) throw Error("预览只读取不超过 512 KiB 的普通文件");
            text = await fs.readFile(target, "utf8");
        }
        total += Buffer.byteLength(text);
        if (total > 512 * 1024) throw Error("预览依赖合计超过 512 KiB");
        sources.set(key, file);
        return text;
    }
    async function visit(file) {
        const key = relative(root, file);
        if (Object.hasOwn(files, key)) return;
        if (!/\.aurs?$/.test(file) || Object.keys(files).length >= 64) throw Error("只能加载最多 64 个视图或样式文件");
        const text = files[key] = await read(file);
        // 整个跳过注释和普通字符串，避免把说明文字里的 import 当作依赖。
        const references = /\/\/[^\n]*|\/\*[\s\S]*?(?:\*\/|$)|<!--[\s\S]*?(?:-->|$)|"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|(?:\buse(?:\s+scoped)?|@import|\bfrom\s*=?|\bsrc\s*=|\bimport)\s*["']([^"'\r\n]+\.aurs?)["']/g;
        for (const match of text.matchAll(references)) {
            const name = match[1];
            if (!name) continue;
            if (path.isAbsolute(name) || name.includes(":")) throw Error("只允许相对路径");
            await visit(path.resolve(path.dirname(file),name));
        }
    }
    await visit(entry);
    const data = entry.replace(/\.aur$/, ".preview.json");
    let state = "{}";
    try { state = await read(data); } catch (e) { if (e.code !== "ENOENT") throw e; }
    return { entry: relative(root, entry), files, state, sources };
}

module.exports = { collect, relative };
