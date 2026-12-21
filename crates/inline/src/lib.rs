//! Aureole 的内联存储。短数组和短文本不分配，超过内联容量时保持相同的访问语义。

mod text;
mod vector;
pub use text::InlineStr;
pub use vector::{InlineVec, IntoIter};
