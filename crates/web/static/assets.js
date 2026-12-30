import init from "./browser.js";

// 每个 JS 实例只编译一次模块、取一次字体。失败后允许下一次挂载重新请求。
let assets;
export function loadAssets() {
    return assets ??= Promise.all([init(), fetch(new URL("./FiraSans-Regular.ttf", import.meta.url))])
        .then(async ([, response]) => {
            if (!response.ok) throw Error("Font unavailable");
            return new Uint8Array(await response.arrayBuffer());
        })
        .catch(error => {
            assets = undefined;
            throw error;
        });
}
