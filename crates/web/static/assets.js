import init from "./browser.js";

export async function loadAssets() {
    const [, response] = await Promise.all([init(), fetch("./FiraSans-Regular.ttf")]);
    if (!response.ok) throw Error("Font unavailable");
    return new Uint8Array(await response.arrayBuffer());
}
