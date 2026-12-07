//! 自由飞行相机的按键状态：`WASD` 前后左右、`Q`/`E` 上下、`Shift` 加速（按物理键位认，换了键盘布局也一样）

use aureole::{Key, KeyEvent, Modifiers, NamedKey};

#[derive(Default)]
pub(crate) struct FlyKeyState {
    w: bool,
    s: bool,
    a: bool,
    d: bool,
    q: bool,
    e: bool,
    shift: bool,
}

impl FlyKeyState {
    pub(crate) fn axes(&self) -> (f32, f32, f32, bool) {
        let fwd = f32::from(self.w) - f32::from(self.s);
        let right = f32::from(self.d) - f32::from(self.a);
        let up = f32::from(self.e) - f32::from(self.q);
        (fwd, right, up, self.shift)
    }

    pub(crate) fn set_key(&mut self, event: &KeyEvent, down: bool) -> bool {
        let p = event.physical.as_ref().map_or("", |k| k.name());
        let matched = match p {
            "KeyW" | "ArrowUp" => {
                self.w = down;
                true
            }
            "KeyS" | "ArrowDown" => {
                self.s = down;
                true
            }
            "KeyA" | "ArrowLeft" => {
                self.a = down;
                true
            }
            "KeyD" | "ArrowRight" => {
                self.d = down;
                true
            }
            "KeyE" | "Space" => {
                self.e = down;
                true
            }
            "KeyQ" => {
                self.q = down;
                true
            }
            "ShiftLeft" | "ShiftRight" => {
                self.shift = down;
                true
            }
            _ => match &event.key {
                Key::Character(c) => match c.as_str() {
                    "w" | "W" => {
                        self.w = down;
                        true
                    }
                    "s" | "S" => {
                        self.s = down;
                        true
                    }
                    "a" | "A" => {
                        self.a = down;
                        true
                    }
                    "d" | "D" => {
                        self.d = down;
                        true
                    }
                    "e" | "E" => {
                        self.e = down;
                        true
                    }
                    "q" | "Q" => {
                        self.q = down;
                        true
                    }
                    _ => false,
                },
                Key::Named(NamedKey::Shift) => {
                    self.shift = down;
                    true
                }
                _ => false,
            },
        };
        if matched {
            self.shift = self.shift || event.modifiers.contains(Modifiers::SHIFT);
        }
        matched
    }
}
