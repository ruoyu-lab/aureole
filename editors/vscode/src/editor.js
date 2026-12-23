import { renderer } from "./preview.js";
const host = acquireVsCodeApi();
const error = document.querySelector("pre");
let current, font, dark = document.body.classList.contains("vscode-dark");
function status(message, ms) {
    document.querySelector("#status").textContent = message ? "预览未更新" : "实时预览 · "+Math.round(ms)+" ms";
    host.postMessage({type:"status",invalid:Boolean(message),message});
    error.hidden = !message;
    error.textContent = message || "";
}
const app = renderer(document.querySelector("canvas"), status, (location, event) => {
    if (event.altKey) host.postMessage({type:"reveal",...location});
});
async function show(reset) {
    if (!current) return;
    await font;
    await app.render({...current,dark}, reset);
}
window.addEventListener("message", e => {
    const msg = e.data;
    if (msg.type === "font") {
        font = app.font(msg.bytes).catch(e => host.postMessage({type:"fontError",message:String(e)}));
    } else if (msg.type === "preview") {
        current = msg;
        show(false);
    } else if (msg.type === "error") {
        current = undefined;
        status(msg.message);
    }
});
document.querySelector("#theme").onclick = () => { dark = !dark; show(false); };
document.querySelector("#reset").onclick = () => show(true);
host.postMessage({type:"ready"});
