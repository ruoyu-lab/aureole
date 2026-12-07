//! 自定义材质着色器：用 WGSL 写一个 `surface` 函数，在打光之前改表面——颜色、法线、金属度、粗糙度、自发光、遮蔽，
//! 或者干脆不打光、输出自己算的颜色，也可以 `discard` 掉一部分。打光、阴影、雾、色调映射照旧由引擎做。
//!
//! ```wgsl
//! // 按网格的自定义顶点数据（比如仿真算出的应力）上色：0 是蓝、1 是红
//! fn surface(input: SurfaceInput, s: Surface) -> Surface {
//!     var out = s;
//!     let t = clamp(input.custom.x, 0.0, 1.0);
//!     out.base_color = vec4<f32>(mix(vec3<f32>(0.1, 0.3, 1.0), vec3<f32>(1.0, 0.2, 0.1), t), 1.0);
//!     return out;
//! }
//! ```
//!
//! 着色器里能用的：
//!
//! - `input: SurfaceInput`：`world_position`（相对场景原点）、`normal`（几何法线）、`view_direction`（指向相机）、
//!   `uv`（套过材质的 UV 变换）、`color`（顶点色乘实例色）、`custom`（[`crate::MeshData::custom`]，插值过，没有时是 0）、
//!   `params`（[`crate::Material3D::params`] 的四组数）、`time`（秒）、`front_facing`。
//! - `s: Surface`：材质参数和贴图算好的 `base_color`、`normal`、`metallic`、`roughness`、`emissive`、`occlusion`、`unlit`，
//!   改完返回。
//! - 两张自己采样的贴图 `shader_tex0`、`shader_tex1`（[`crate::Material3D::shader_textures`]，没绑时是白图）和采样器 `shader_sampler`。
//!
//! 着色器只改表面看起来的样子，不改形状：投影、拾取、线框和屏幕空间反射仍按网格本身和材质参数算。
//! 自己写的辅助函数名字别和引擎的撞（加个自己的前缀最稳），撞了 [`crate::Scene3D::add_shader`] 会报错。

use std::fmt;

use aureole::gpu::wgpu::naga;

use crate::renderer::custom_pbr_shader_source;

/// 自定义着色器写错的地方（[`crate::Scene3D::add_shader`] 当场校验时给出）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderError {
    /// 在自己写的代码里的第几行（从 1 起）；错不在自己写的代码里时没有
    pub line: Option<u32>,
    /// 第几列（从 1 起，按字节）
    pub column: Option<u32>,
    /// 出错的原因（着色器编译器给的原文）
    pub message: String,
}

impl fmt::Display for ShaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.line, self.column) {
            (Some(line), Some(column)) => write!(f, "第 {line} 行第 {column} 列：{}", self.message),
            (Some(line), None) => write!(f, "第 {line} 行：{}", self.message),
            _ => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for ShaderError {}

/// 把用户写的 `surface` 接进材质着色器，整个解析、校验一遍（和显卡上编译用的是同一份源码）
pub(crate) fn validate(user: &str) -> Result<(), ShaderError> {
    if !user.contains("fn surface") {
        return Err(ShaderError { line: None, column: None, message: "要定义 fn surface(input: SurfaceInput, s: Surface) -> Surface".into() });
    }
    let (source, first_line) = custom_pbr_shader_source(user);
    let module = naga::front::wgsl::parse_str(&source).map_err(|e| {
        let mut message = e.message().to_string();
        for note in e.notes() {
            message.push('；');
            message.push_str(note);
        }
        // 第一处标注是出错的地方，后面的是补充
        let spans: Vec<_> = e.labels().map(|(span, _)| span).collect();
        located(&spans, &source, first_line, message)
    })?;
    let mut validator = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::default());
    validator.validate(&module).map_err(|e| {
        // 一层层的原因里最里面那层最具体（外面几层只说哪个函数、哪个表达式不对）
        let mut cause: &dyn std::error::Error = e.as_inner();
        while let Some(inner) = cause.source() {
            cause = inner;
        }
        // 几处位置从外到里（整个函数、某个表达式……），最短的那处最准
        let mut spans: Vec<_> = e.spans().map(|(span, _)| *span).collect();
        spans.sort_by_key(|span| span.to_range().map_or(usize::MAX, |r| r.len()));
        located(&spans, &source, first_line, cause.to_string())
    })?;
    Ok(())
}

/// 编译器标出的几处位置里，取第一个落在用户代码里的，换算成用户代码里的行号（都在引擎自己的代码里时不给行号）
fn located(spans: &[naga::Span], source: &str, first_line: usize, message: String) -> ShaderError {
    let first_line = first_line as u32;
    let location = spans.iter().filter(|span| span.is_defined()).map(|span| span.location(source)).find(|loc| loc.line_number >= first_line);
    match location {
        Some(loc) => ShaderError { line: Some(loc.line_number - first_line + 1), column: Some(loc.line_position), message },
        None => ShaderError { line: None, column: None, message },
    }
}
