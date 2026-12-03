//! 网页的底色（[`WebController::set_background`]）：页面自己没画背景的地方显示什么。默认白色；透明的时候透出网页视图
//! 下面的东西（框架画的界面、窗口的材质），网页视图当成普通元素合成，所以圆角、半透明、叠在别的元素上都对。
//!
//! 建网页时按它设内核的底色；打开以后改的经 DevTools 协议改（`Emulation.setDefaultBackgroundColorOverride`），
//! 不用重建网页。内核替页面开的新窗口用打开它的页面的底色。

use aureole::Color;

use crate::WebController;
use crate::state::Shared;

impl WebController {
    /// 网页的底色（[`WebController::set_background`]）
    pub fn background(&self) -> Color {
        let [a, r, g, b] = self.shared.page.background().to_be_bytes();
        Color([r, g, b, a])
    }

    /// 页面自己没画背景的地方显示 `color`：[`Color::TRANSPARENT`] 透出网页视图下面的东西。打开着的网页马上换
    pub fn set_background(&self, color: Color) {
        if self.shared.page.background() != argb(color) {
            self.shared.page.set_background(argb(color));
            apply(&self.shared);
        }
    }
}

/// 内核的底色：`0xAARRGGBB`
pub(crate) fn argb(color: Color) -> u32 {
    let [r, g, b, a] = color.0;
    u32::from_be_bytes([a, r, g, b])
}

/// 打开着的网页换成记着的底色（网页刚建好时，默认的白色不用换）
pub(crate) fn apply(shared: &Shared) {
    let argb = shared.page.background();
    let [a, r, g, b] = argb.to_be_bytes();
    let white = argb == 0xFFFF_FFFF;
    if !white || shared.background_overridden.get() {
        shared.background_overridden.set(true);
        let params = serde_json::json!({ "color": { "r": r, "g": g, "b": b, "a": f64::from(a) / 255.0 } });
        crate::devtools::command(shared, "Emulation.setDefaultBackgroundColorOverride", params);
    }
}
