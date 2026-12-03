//! SVG 的路径数据（`<path d="...">`）：全部命令，以及实际文件里常见的紧凑写法——省略重复的命令、数字之间不留空
//! （`0-20`、`.5.5`）、圆弧的两个标志连着写（`a1 1 0 01.5.5`）、科学计数。
//!
//! 出错时留下出错之前的部分（SVG 规定的做法），返回错在第几个字节。

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use zeno::{Command, Point};

/// 解析：命令，和错在第几个字节（全部读完时是 `None`）
pub(super) fn parse(data: &str) -> (Vec<Command>, Option<usize>) {
    let mut parser = Parser { data: data.as_bytes(), at: 0, commands: Vec::new(), start: [0.0; 2], current: [0.0; 2], control: Control::None };
    let error = parser.run();
    (parser.commands, error)
}

/// 上一条曲线的第二个控制点，`S`、`T` 对着它反射
#[derive(Clone, Copy)]
enum Control {
    None,
    Cubic([f32; 2]),
    Quadratic([f32; 2]),
}

struct Parser<'a> {
    data: &'a [u8],
    at: usize,
    commands: Vec<Command>,
    /// 当前子路径的起点
    start: [f32; 2],
    current: [f32; 2],
    control: Control,
}

impl Parser<'_> {
    fn run(&mut self) -> Option<usize> {
        // 省略命令时接着用的命令
        let mut repeat = None;
        loop {
            self.skip_space();
            // 读完了：没有错
            let byte = *self.data.get(self.at)?;
            let at = self.at;
            let command = if byte.is_ascii_alphabetic() {
                self.at += 1;
                byte
            } else {
                // 逗号只能在参数之间
                self.skip_comma();
                match repeat {
                    Some(command) => command,
                    None => return Some(at),
                }
            };
            // 路径必须从移动开始
            if self.commands.is_empty() && !matches!(command, b'M' | b'm') {
                return Some(at);
            }
            if self.command(command).is_none() {
                return Some(at);
            }
            repeat = match command {
                // 移动后面省略命令的是连线
                b'M' => Some(b'L'),
                b'm' => Some(b'l'),
                b'Z' | b'z' => None,
                other => Some(other),
            };
        }
    }

    /// 一条命令和它的一组参数；参数不对时什么都不加
    fn command(&mut self, command: u8) -> Option<()> {
        let relative = command.is_ascii_lowercase();
        let [x0, y0] = self.current;
        let mut control = Control::None;
        match command.to_ascii_uppercase() {
            b'M' => {
                self.current = self.point(relative)?;
                self.start = self.current;
                self.commands.push(Command::MoveTo(point(self.current)));
            }
            b'L' => {
                let to = self.point(relative)?;
                self.line(to);
            }
            b'H' => {
                let x = self.number()? + if relative { x0 } else { 0.0 };
                self.line([x, y0]);
            }
            b'V' => {
                let y = self.number()? + if relative { y0 } else { 0.0 };
                self.line([x0, y]);
            }
            b'C' => {
                let (c1, c2, to) = (self.point(relative)?, self.point(relative)?, self.point(relative)?);
                control = self.cubic(c1, c2, to);
            }
            b'S' => {
                let (c2, to) = (self.point(relative)?, self.point(relative)?);
                let c1 = if let Control::Cubic(c) = self.control { [2.0 * x0 - c[0], 2.0 * y0 - c[1]] } else { self.current };
                control = self.cubic(c1, c2, to);
            }
            b'Q' => {
                let (c, to) = (self.point(relative)?, self.point(relative)?);
                control = self.quadratic(c, to);
            }
            b'T' => {
                let to = self.point(relative)?;
                let c = if let Control::Quadratic(c) = self.control { [2.0 * x0 - c[0], 2.0 * y0 - c[1]] } else { self.current };
                control = self.quadratic(c, to);
            }
            b'A' => {
                let (rx, ry, rotation) = (self.number()?, self.number()?, self.number()?);
                let (large, sweep) = (self.flag()?, self.flag()?);
                let to = self.point(relative)?;
                self.arc([rx.abs(), ry.abs()], rotation.to_radians(), large, sweep, to);
            }
            b'Z' => {
                self.current = self.start;
                self.commands.push(Command::Close);
            }
            _ => return None,
        }
        self.control = control;
        Some(())
    }

    fn line(&mut self, to: [f32; 2]) {
        self.current = to;
        self.commands.push(Command::LineTo(point(to)));
    }

    fn cubic(&mut self, c1: [f32; 2], c2: [f32; 2], to: [f32; 2]) -> Control {
        self.current = to;
        self.commands.push(Command::CurveTo(point(c1), point(c2), point(to)));
        Control::Cubic(c2)
    }

    fn quadratic(&mut self, c: [f32; 2], to: [f32; 2]) -> Control {
        self.current = to;
        self.commands.push(Command::QuadTo(point(c), point(to)));
        Control::Quadratic(c)
    }

    /// 椭圆弧：换算成圆心和角度（SVG 规范附录里的做法），每段不超过四分之一圈，各用一条三次贝塞尔
    fn arc(&mut self, [mut rx, mut ry]: [f32; 2], rotation: f32, large: bool, sweep: bool, to: [f32; 2]) {
        let from = self.current;
        if from == to {
            return;
        }
        if rx == 0.0 || ry == 0.0 {
            return self.line(to);
        }
        let (sin, cos) = rotation.sin_cos();
        // 两个端点到中点的一半，转到椭圆的轴上
        let half = [(from[0] - to[0]) / 2.0, (from[1] - to[1]) / 2.0];
        let [x, y] = [cos * half[0] + sin * half[1], -sin * half[0] + cos * half[1]];
        // 半径太小够不着两端时，等比放大到正好够得着
        let scale = (x * x) / (rx * rx) + (y * y) / (ry * ry);
        if scale > 1.0 {
            rx *= scale.sqrt();
            ry *= scale.sqrt();
        }
        let (rx2, ry2) = (rx * rx, ry * ry);
        let below = rx2 * y * y + ry2 * x * x;
        let root = ((rx2 * ry2 - below) / below).max(0.0).sqrt() * if large == sweep { -1.0 } else { 1.0 };
        let [cx, cy] = [root * rx * y / ry, -root * ry * x / rx];
        let center = [cos * cx - sin * cy + (from[0] + to[0]) / 2.0, sin * cx + cos * cy + (from[1] + to[1]) / 2.0];
        let first = ((y - cy) / ry).atan2((x - cx) / rx);
        let last = ((-y - cy) / ry).atan2((-x - cx) / rx);
        let mut turn = last - first;
        if sweep && turn < 0.0 {
            turn += TAU;
        } else if !sweep && turn > 0.0 {
            turn -= TAU;
        }
        // 正好半圈时浮点误差会让它差一点点，不要因此多分一段
        let pieces = (turn.abs() / FRAC_PI_2 - 1e-3).ceil().max(1.0);
        let step = turn / pieces;
        let k = 4.0 / 3.0 * (step / 4.0).tan();
        // 单位圆上的点和切线换回原来的坐标
        let place = |[u, v]: [f32; 2]| [center[0] + cos * rx * u - sin * ry * v, center[1] + sin * rx * u + cos * ry * v];
        for i in 0..pieces as usize {
            let (a, b) = (first + step * i as f32, first + step * (i + 1) as f32);
            let ((sa, ca), (sb, cb)) = (a.sin_cos(), b.sin_cos());
            let end = if i + 1 == pieces as usize { to } else { place([cb, sb]) };
            self.cubic(place([ca - k * sa, sa + k * ca]), place([cb + k * sb, sb - k * cb]), end);
        }
        debug_assert!(turn.abs() <= 2.0 * PI + 1e-3);
    }

    /// 一个点；相对的加上当前的位置
    fn point(&mut self, relative: bool) -> Option<[f32; 2]> {
        let (x, y) = (self.number()?, self.number()?);
        let [x0, y0] = if relative { self.current } else { [0.0; 2] };
        Some([x + x0, y + y0])
    }

    /// 一个数：读到不能再接着读为止，后面不用有空白
    fn number(&mut self) -> Option<f32> {
        self.skip_separator();
        let start = self.at;
        let mut end = start;
        if matches!(self.data.get(end), Some(b'+' | b'-')) {
            end += 1;
        }
        let digits = |mut at: usize| {
            while self.data.get(at).is_some_and(u8::is_ascii_digit) {
                at += 1;
            }
            at
        };
        let whole = digits(end);
        let mut read = whole - end;
        end = whole;
        if self.data.get(end) == Some(&b'.') {
            let fraction = digits(end + 1);
            read += fraction - end - 1;
            end = fraction;
        }
        if read == 0 {
            return None;
        }
        if matches!(self.data.get(end), Some(b'e' | b'E')) {
            let sign = end + 1 + usize::from(matches!(self.data.get(end + 1), Some(b'+' | b'-')));
            let exponent = digits(sign);
            if exponent > sign {
                end = exponent;
            }
        }
        let value = std::str::from_utf8(&self.data[start..end]).ok()?.parse::<f32>().ok().filter(|v| v.is_finite())?;
        self.at = end;
        Some(value)
    }

    /// 圆弧的标志：一个 `0` 或 `1`，后面可以直接接下一个数
    fn flag(&mut self) -> Option<bool> {
        self.skip_separator();
        let flag = match self.data.get(self.at)? {
            b'0' => false,
            b'1' => true,
            _ => return None,
        };
        self.at += 1;
        Some(flag)
    }

    fn skip_space(&mut self) {
        while self.data.get(self.at).is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)) {
            self.at += 1;
        }
    }

    fn skip_comma(&mut self) {
        if self.data.get(self.at) == Some(&b',') {
            self.at += 1;
        }
    }

    /// 参数之间：空白，最多一个逗号
    fn skip_separator(&mut self) {
        self.skip_space();
        self.skip_comma();
        self.skip_space();
    }
}

fn point([x, y]: [f32; 2]) -> Point {
    Point::new(x, y)
}
