import init from "./browser.js";

export async function loadAssets() {
    const [, response] = await Promise.all([init(), fetch(new URL("./FiraSans-Regular.ttf", import.meta.url))]);
    if (!response.ok) throw Error("Font unavailable");
    return new Uint8Array(await response.arrayBuffer());
}
