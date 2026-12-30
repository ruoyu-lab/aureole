import { build } from "esbuild";
import { copyFile, mkdir } from "node:fs/promises";
import { join } from "node:path";

await build({entryPoints:["src/extension.js"],bundle:true,platform:"node",external:["vscode"],outfile:"dist/extension.js"});
await mkdir("dist/web",{recursive:true});
const base = process.env.AUREOLE_PLAYGROUND_DIR || "../../target/aureole-playground";
for (const asset of ["browser.js","browser_bg.wasm","FiraSans-Regular.ttf","FiraSans-LICENSE.txt",
    "PreviewSC.ttf","PreviewSC-LICENSE.txt","assets.js","host.js","scenes.js","preview.js","dom.js",
    "frames.js","shader.js","gpu.js","bands.js","spawn.js","band-worker.js","worker.js"]) {
    await copyFile(join(base, asset),join("dist/web",asset));
}
for (const file of ["editor.css","editor.js"]) await copyFile("src/"+file,"dist/web/"+file);
