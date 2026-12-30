import { startScene } from "./scenes.js";
import { loadAssets } from "./assets.js";
import { frameLoop, selectGPU } from "./frames.js";
import { measure } from "./measure.js";

// 离线单文件把同样的入口放进模块 Worker。
function serve() {
    let loop;
    const error = reason => postMessage({ type: "error", message: String(reason) });
    self.onmessage = async ({ data }) => {
        try {
            switch (data.type) {
                case "prepare": {
                    if (!self.requestAnimationFrame) throw Error("Worker animation frames unavailable");
                    if (data.requireGPU && !navigator.gpu) throw Error("WebGPU only available on main thread");
                    const [font, gpu] = await Promise.all([loadAssets(), selectGPU(data.backend)]);
                    const view = startScene(data.scene, font, data.size);
                    loop = frameLoop(view, gpu, {
                        workers: data.workers,
                        onFrames: data.profile ? frames => postMessage({ type: "frames", frames }) : null,
                        dom: update => postMessage({ type: "dom", update }),
                        cursor: value => postMessage({ type: "cursor", value }),
                        replace: () => postMessage({ type: "replace" }),
                        error,
                    });
                    postMessage({ type: "ready", backend: gpu ? "webgpu" : "cpu" });
                    break;
                }
                case "attach":
                    loop.visible(data.visible);
                    loop.attach(data.canvas);
                    break;
                case "visibility":
                    loop.visible(data.visible);
                    break;
                case "input":
                    if (data.inputTime != null) loop.markInput(data.inputTime);
                    for (const event of data.events) {
                        const result = loop.input(...event);
                        if (event[0] === "copy" && typeof result === "string" && result) {
                            postMessage({ type: "clipboard", text: result });
                        }
                    }
                    if (data.ack) postMessage({ type: "ack" });
                    break;
                case "measure": {
                    const values = await measure(data.canvas, data.options, () => postMessage({ type: "warm" }));
                    postMessage({ type: "result", values });
                    break;
                }
            }
        } catch (e) {
            error(e);
        }
    };
}
serve();
