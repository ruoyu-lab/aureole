//! 视口环境光的 GGX 分离和查找表。只在构建时积分，无需在首次绘制时计算。

#[path = "src/half.rs"]
mod half;

use std::f64::consts::TAU;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/half.rs");
    const SIZE: usize = 64;
    const SAMPLES: u32 = 256;
    let mut bytes = Vec::with_capacity(SIZE * SIZE * 4);
    for y in 0..SIZE {
        let roughness = (y as f64 + 0.5) / SIZE as f64;
        let a2 = roughness.powi(4);
        let normals: Vec<_> = (0..SAMPLES).map(|i| {
            let u = f64::from(i.reverse_bits()) / 4294967296.0;
            let z = ((1.0 - u) / ((1.0 - u) + a2 * u)).sqrt();
            let x = (TAU * f64::from(i) / f64::from(SAMPLES)).cos() * (1.0 - z * z).max(0.0).sqrt();
            (x, z)
        }).collect();
        for x in 0..SIZE {
            let nv = (x as f64 + 0.5) / SIZE as f64;
            let vx = (1.0 - nv * nv).sqrt();
            let mut terms = [0.0, 0.0];
            for &(hx, hz) in &normals {
                let vh = (vx * hx + nv * hz).clamp(0.0, 1.0);
                let nl = 2.0 * vh * hz - nv;
                if nl <= 0.0 {
                    continue;
                }
                // 对应主通道的高度相关 Smith 可见性。
                let root = |d: f64| (d * d * (1.0 - a2) + a2).sqrt();
                let weight = 2.0 * nl * vh / (hz * (nl * root(nv) + nv * root(nl)));
                let f = (1.0 - vh).powi(5);
                terms[0] += weight * (1.0 - f);
                terms[1] += weight * f;
            }
            for term in terms {
                bytes.extend_from_slice(&half::f32_to_f16_bits((term / f64::from(SAMPLES)) as f32).to_le_bytes());
            }
        }
    }
    let path = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("ggx.rg16");
    std::fs::write(path, bytes).unwrap();
}
