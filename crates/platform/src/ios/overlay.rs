//! iOS 的原生覆盖层（见 [`crate::overlay`]）：裁剪容器加在框架画面所在视图（根视图控制器的视图）的上面。都在主线程上。

use objc2::rc::Retained;
use objc2::{MainThreadMarker, Message};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_ui_kit::{UIColor, UIView};

/// 一个覆盖层：裁剪容器和放在里面的系统视图
pub struct Overlay {
    clip: Retained<UIView>,
    content: Retained<UIView>,
}

fn rect([x, y, width, height]: [f32; 4]) -> CGRect {
    CGRect::new(CGPoint::new(f64::from(x), f64::from(y)), CGSize::new(f64::from(width), f64::from(height)))
}

impl Overlay {
    /// 把 `content` 放进新的裁剪容器，加到框架的画面上面（先藏着，[`Overlay::place`] 以后才看得见）。
    /// 框架的视图还没有时是 `None`
    pub fn new(mtm: MainThreadMarker, content: &UIView) -> Option<Self> {
        let host = super::active_window(mtm)?.rootViewController()?.view()?;
        let clip = UIView::new(mtm);
        clip.setClipsToBounds(true);
        clip.setBackgroundColor(Some(&UIColor::clearColor()));
        clip.setHidden(true);
        clip.addSubview(content);
        host.addSubview(&clip);
        Some(Self { clip, content: content.retain() })
    }

    /// 放到元素的位置：`frame` 是整个元素，`visible` 是看得见的部分；`None` 时藏起来
    pub fn place(&self, frame: [f32; 4], visible: Option<[f32; 4]>) {
        let Some(visible) = visible else {
            self.clip.setHidden(true);
            return;
        };
        self.clip.setFrame(rect(visible));
        self.content.setFrame(rect([frame[0] - visible[0], frame[1] - visible[1], frame[2], frame[3]]));
        self.clip.setHidden(false);
    }

    /// 放在里面的系统视图
    pub fn content(&self) -> &UIView {
        &self.content
    }

    /// 拿下来
    pub fn remove(self) {
        self.clip.removeFromSuperview();
    }
}
