//! 进入这一页时才向系统枚举端点。画面和声音独立选择，投到会议室的屏幕时也可以继续用耳机。

use super::{Page, Popup, back_item, check, drill, list_height, menu_item, separator, shorten};
use crate::{Player, VideoOutput};
use aureole_core::{Element, Signal, column, rect, scroll_y_fit, text};
use aureole_core::theme::tone;

pub(super) fn entry(player: &Player, page: Signal<Page>) -> Element {
    let p = player.clone();
    rect().child_when(
        move || {
            let devices = cfg!(any(target_os = "macos", windows, target_os = "ios"));
            p.info().is_some_and(|i| i.has_audio() && devices || i.has_video() && p.video_outputs().len() > 1)
        },
        move || menu_item("播放设备", drill(String::new)).name("video-menu-outputs").on_click(move || page.set(Page::Outputs)),
    )
}

pub(super) fn page(player: &Player, page: Signal<Page>, popup: &Popup) -> Element {
    let mut list = column();
    let outputs = player.video_outputs();
    if outputs.len() > 1 {
        list = list.child(section("画面输出"));
        for (i, output) in outputs.into_iter().enumerate() {
            let (p, selected, target, close) = (player.clone(), player.clone(), output.clone(), popup.clone());
            let name = match &output {
                VideoOutput::Inline => "video-inline".into(),
                VideoOutput::PictureInPicture => "video-pip".into(),
                VideoOutput::Display(_) => format!("video-display-{i}"),
            };
            let label = output.label();
            list = list.child(menu_item(shorten(&label, 16), check(move || selected.video_output() == target))
                .accessibility_name(move || label.clone())
                .name(name)
                .on_click(move || {
                    close.hide();
                    if let Err(error) = p.set_video_output(output.clone()) {
                        p.report_output_error(error);
                    }
                }));
        }
    }
    if player.info().is_some_and(|i| i.has_audio()) {
        #[cfg(any(target_os = "macos", windows))]
        {
            list = list.child(section("声音输出"));
            match crate::audio_devices() {
                Ok(devices) => {
                    list = list.child(device_item(player, None, 0));
                    for (i, device) in devices.into_iter().enumerate() {
                        list = list.child(device_item(player, Some(device), i + 1));
                    }
                }
                Err(error) => list = list.child(section(&error.to_string())),
            }
        }
        #[cfg(target_os = "ios")]
        {
            list = list.child(aureole_core::row().align(aureole_core::Align::Center)
                .child(section("AirPlay").grow(1)).child(crate::route_picker()));
        }
    }
    let p = player.clone();
    let message = rect().child_keyed(move || p.output_error().map(|e| e.to_string()), |error| {
        error.map_or_else(rect, |s| section(&s))
    });
    column().child(back_item("播放设备", page)).child(separator()).child(scroll_y_fit(list.child(message)).max_height(list_height))
}

fn section(label: &str) -> Element {
    text(label.to_owned()).font_size(11).color(tone(|p| p.muted)).padding_x(8).padding_y(4)
}

#[cfg(any(target_os = "macos", windows))]
fn device_item(player: &Player, device: Option<crate::AudioDevice>, index: usize) -> Element {
    let (p, selected, target) = (player.clone(), player.clone(), device.clone());
    let name = device.as_ref().map_or("跟随系统", |d| d.name()).to_owned();
    menu_item(shorten(&name, 15), check(move || selected.audio_device() == target))
        .name(format!("video-device-{index}"))
        .accessibility_name(move || name.clone())
        .on_click(move || p.set_audio_device(device.clone()))
}
