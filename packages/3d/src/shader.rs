//! 自定义材质着色器：用 WGSL 写 `surface`（改表面材质属性）和/或 `vertex`（改物体空间位置和法线）。
//!
//! - **自定义表面 `surface(input: SurfaceInput, s: Surface) -> Surface`**：在打光之前改表面——颜色、法线、
//!   金属度、粗糙度、自发光、遮蔽，或者不打光直接输出自算颜色，也可以 `discard`；打光、阴影、雾、色调映射照旧由引擎做。
//! - **自定义顶点 `vertex(input: VertexInput, v: Vertex) -> Vertex`**：在物体空间改位置和法线（风吹、波浪、顶点动画），
//!   拿得到时间 `time`、实例编号 `instance_index`、自定义顶点数据 `custom` 和材质参数 `params`；
//!   光栅主通道、阴影通道、拾取 ID 通道、运动矢量（上一帧位置按上一帧时间计算）与路径追踪（计算着色器先变形再更新加速结构）
//!   使用同一段 `vertex` 代码，保证形状一致。
//!
//! 两者可以只写其一，也可以同时写在同一份 WGSL 源码里：
//!
//! ```wgsl
//! fn vertex(input: VertexInput, v: Vertex) -> Vertex {
//!     var out = v;
//!     let wave = sin(input.position.x * 2.0 + input.time * 3.0) * 0.25;
//!     out.position.y += wave;
//!     return out;
//! }
//!
//! fn surface(input: SurfaceInput, s: Surface) -> Surface {
//!     var out = s;
//!     let t = clamp(input.custom.x, 0.0, 1.0);
//!     out.base_color = vec4<f32>(mix(vec3<f32>(0.1, 0.3, 1.0), vec3<f32>(1.0, 0.2, 0.1), t), 1.0);
//!     return out;
//! }
//! ```
//!
//! 自己写的辅助函数名字别和引擎的撞（加个自己的前缀最稳），撞了 [`crate::Scene3D::add_shader`] 会报错。

use std::fmt;

use aureole::gpu::wgpu::naga;

use crate::renderer::{custom_deform_shader_source, custom_pbr_shader_source};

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

/// 扫描用户 WGSL 源码（跳过 `//` 与 `/* ... */` 注释），检测是否定义了顶层 `fn vertex` 和 `fn surface`
pub(crate) fn shader_entry_points(user: &str) -> (bool, bool) {
    let has_vertex = find_top_level_fn(user, "vertex").is_some();
    let has_surface = find_top_level_fn(user, "surface").is_some();
    (has_vertex, has_surface)
}

/// 将用户 WGSL 中的顶层 `fn surface(...) { ... }` 替换为等量空行（严格保持其余代码的行号不变），
/// 以便阴影、拾取与路径追踪计算着色器共享 `fn vertex` 及其辅助函数而不受片元专属语法（如 `discard`、`shader_tex0`）影响
pub(crate) fn strip_surface_function(user: &str) -> String {
    let Some((start, end)) = find_top_level_fn(user, "surface") else {
        return user.to_owned();
    };
    let mut out = String::with_capacity(user.len());
    out.push_str(&user[..start]);
    for b in user[start..end].bytes() {
        if b == b'\n' {
            out.push('\n');
        }
    }
    out.push_str(&user[end..]);
    out
}

/// 查找顶层函数 `fn <target>(...) { ... }` 在源码中的字节范围 `[start, end)`（跳过注释并匹配大括号层级）
fn find_top_level_fn(src: &str, target: &str) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut brace_depth = 0usize;

    while i < len {
        // 跳过行注释
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // 跳过块注释（支持嵌套）
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let mut depth = 1usize;
            i += 2;
            while i + 1 < len && depth > 0 {
                if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        let b = bytes[i];
        if b == b'{' {
            brace_depth += 1;
            i += 1;
            continue;
        }
        if b == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            i += 1;
            continue;
        }
        if brace_depth == 0 && is_ident_start(b) {
            let start = i;
            while i < len && is_ident_cont(bytes[i]) {
                i += 1;
            }
            if &src[start..i] == "fn" {
                let after_fn = skip_ws_and_comments(src, i);
                if after_fn < len && is_ident_start(bytes[after_fn]) {
                    let mut name_end = after_fn;
                    while name_end < len && is_ident_cont(bytes[name_end]) {
                        name_end += 1;
                    }
                    if &src[after_fn..name_end] == target {
                        let after_name = skip_ws_and_comments(src, name_end);
                        if after_name < len && bytes[after_name] == b'(' {
                            // 扫描到函数体结束的大括号
                            if let Some(body_end) = find_fn_body_end(src, after_name) {
                                return Some((start, body_end));
                            }
                        }
                    }
                }
            }
            continue;
        }
        i += 1;
    }
    None
}

fn find_fn_body_end(src: &str, mut i: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut started = false;
    let mut depth = 0usize;
    while i < len {
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let mut cdepth = 1usize;
            i += 2;
            while i + 1 < len && cdepth > 0 {
                if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    cdepth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    cdepth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if bytes[i] == b'{' {
            started = true;
            depth += 1;
        } else if bytes[i] == b'}' && started {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
        i += 1;
    }
    None
}

fn skip_ws_and_comments(src: &str, mut i: usize) -> usize {
    let bytes = src.as_bytes();
    let len = bytes.len();
    while i < len {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let mut depth = 1usize;
            i += 2;
            while i + 1 < len && depth > 0 {
                if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else {
            break;
        }
    }
    i
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// 把用户写的 `surface` / `vertex` 接进着色器模板，用 naga 解析并校验（和显卡上编译用的是同一份源码）
pub(crate) fn validate(user: &str) -> Result<(), ShaderError> {
    let (has_vertex, has_surface) = shader_entry_points(user);
    if !has_surface && !has_vertex {
        return Err(ShaderError {
            line: None,
            column: None,
            message: "要定义 fn surface(input: SurfaceInput, s: Surface) -> Surface 或 fn vertex(input: VertexInput, v: Vertex) -> Vertex".into(),
        });
    }
    let user_lines = user.lines().count().max(1);
    let (source, first_line) = custom_pbr_shader_source(user);
    let module = parse_wgsl(&source, first_line, user_lines)?;
    if has_vertex {
        // 先校验路径追踪/变形计算着色器使用的纯顶点变体，便于把 vertex() 中误用片元专属资源的报错精准指向用户行列
        let (deform_src, deform_first_line) = custom_deform_shader_source(user);
        let deform_mod = parse_wgsl(&deform_src, deform_first_line, user_lines)?;
        validate_module(&deform_mod, &deform_src, deform_first_line, user_lines)?;
    }
    validate_module(&module, &source, first_line, user_lines)?;
    Ok(())
}

fn parse_wgsl(source: &str, first_line: usize, user_lines: usize) -> Result<naga::Module, ShaderError> {
    naga::front::wgsl::parse_str(source).map_err(|e| {
        let mut message = e.message().to_string();
        for note in e.notes() {
            message.push('；');
            message.push_str(note);
        }
        // 第一处标注是出错的地方，后面的是补充
        let spans: Vec<_> = e.labels().map(|(span, _)| span).collect();
        located(&spans, source, first_line, user_lines, message)
    })
}

fn validate_module(module: &naga::Module, source: &str, first_line: usize, user_lines: usize) -> Result<(), ShaderError> {
    let mut validator = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::default());
    validator.validate(module).map_err(|e| {
        // 一层层的原因里最里面那层最具体（外面几层只说哪个函数、哪个表达式不对）
        let mut cause: &dyn std::error::Error = e.as_inner();
        while let Some(inner) = cause.source() {
            cause = inner;
        }
        // 几处位置从外到里（整个函数、某个表达式……），最短的那处最准
        let mut spans: Vec<_> = e.spans().map(|(span, _)| *span).collect();
        spans.sort_by_key(|span| span.to_range().map_or(usize::MAX, |r| r.len()));
        located(&spans, source, first_line, user_lines, cause.to_string())
    })?;
    Ok(())
}

/// 编译器标出的几处位置里，取第一个落在用户代码里的，换算成用户代码里的行号（都在引擎自己的代码里时不给行号）
fn located(spans: &[naga::Span], source: &str, first_line: usize, user_lines: usize, message: String) -> ShaderError {
    let first_line = first_line as u32;
    let last_line = first_line.saturating_add(user_lines as u32).saturating_sub(1);
    let location = spans
        .iter()
        .filter(|span| span.is_defined())
        .map(|span| span.location(source))
        .find(|loc| loc.line_number >= first_line && loc.line_number <= last_line);
    match location {
        Some(loc) => ShaderError { line: Some(loc.line_number - first_line + 1), column: Some(loc.line_position), message },
        None => ShaderError { line: None, column: None, message },
    }
}
