//! 仅在开发工具选中节点时，由组件按需补充对象信息。

use std::rc::Rc;

use crate::{Element, Rect};

pub(crate) type Provider = Rc<dyn Fn(Option<[f32; 2]>) -> Inspection>;

/// 开发工具显示的对象。坐标以元素左上角为原点，单位为逻辑像素。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inspection {
    /// 对象名。
    pub title: String,
    /// 命中区域或选中范围。
    pub bounds: Option<Rect>,
    /// 按登记顺序显示的只读字段。
    pub fields: Vec<(String, String)>,
}

impl Inspection {
    /// 用组件名或命中的对象名创建详情。
    pub fn new(title: impl Into<String>) -> Self {
        Self { title: title.into(), ..Self::default() }
    }

    /// 在检查器里显示对象的局部矩形。
    pub fn bounds(mut self, bounds: Rect) -> Self {
        self.bounds = Some(bounds);
        self
    }

    /// 加入一个名称和值。只提供当前选区所需的摘要。
    pub fn field(mut self, name: impl Into<String>, value: impl ToString) -> Self {
        self.fields.push((name.into(), value.to_string()));
        self
    }
}

impl Element {
    /// 给这个元素登记只读的开发工具检查器，卸载时随节点释放。
    /// 从结构树选中时传 None；在应用中点选时传元素局部坐标，可用 [crate::CanvasHits::at] 查询。
    /// 开发工具拉取或刷新所选元素的详情时调用，不订阅信号。请勿在回调中修改界面。
    pub fn inspect_with(mut self, inspect: impl Fn(Option<[f32; 2]>) -> Inspection + 'static) -> Self {
        self.inspection = Some(Rc::new(inspect));
        self
    }
}
