//! 可绑定的设计变量。主题保存定义，组件读取当前作用域中的值。
use crate::{
    IntoProp, Prop,
    theme::{self, Theme},
};
use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// 有类型的设计变量。相同的名称在同一主题中只保留最后一个定义。
/// 名称或类型不匹配时读取声明的默认值，未设置变量的主题也可以使用组件。
///
/// ```
/// use aureole_core::{Color, DesignToken, theme::{Theme, set_theme}, rect};
/// const BRAND: DesignToken<Color> = DesignToken::new("brand", Color::BLACK);
/// set_theme(Theme::new().token(BRAND, Color::WHITE));
/// assert_eq!(BRAND.get(), Color::WHITE);
/// let _ = rect().background(BRAND);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesignToken<T> {
    name: &'static str,
    fallback: T,
}

impl<T> DesignToken<T> {
    /// 名称不含声明式样式中的双连字符前缀。
    pub const fn new(name: &'static str, fallback: T) -> Self {
        Self { name, fallback }
    }

    /// 返回 Rust 和声明式样式共用的名称。
    pub const fn name(&self) -> &'static str {
        self.name
    }
}

impl<T: Clone + 'static> DesignToken<T> {
    /// 读取当前主题及动态定义。可在响应式闭包中使用。
    pub fn get(&self) -> T {
        theme::theme()
            .token_value(self.name)
            .unwrap_or_else(|| self.fallback.clone())
    }
}

impl<T: Clone + 'static> IntoProp<T> for DesignToken<T> {
    fn into_prop(self) -> Prop<T> {
        Prop::Dynamic(Box::new(move || self.get()))
    }

    fn into_token_prop(self) -> Prop<Option<T>> {
        Prop::Dynamic(Box::new(move || Some(self.get())))
    }
}

#[derive(Default, Clone)]
pub(crate) struct Tokens(HashMap<&'static str, Rc<dyn Any>>);

struct Frame {
    id: *const (),
    cyclic: bool,
}

thread_local! {
    static READING: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
}

struct Reading;

impl Reading {
    fn enter(id: *const ()) -> Option<Self> {
        READING.with(|stack| {
            let mut chain = stack.borrow_mut();
            if let Some(start) = chain.iter().position(|frame| frame.id == id) {
                // 内层 DesignToken::get 会提供 Rust 备用值。标记环内各层，避免它覆盖 var() 自己的备用值。
                for frame in &mut chain[start..] {
                    frame.cyclic = true;
                }
                return None;
            }
            if chain.len() >= 64 {
                return None;
            }
            chain.push(Frame { id, cyclic: false });
            Some(Self)
        })
    }

    fn cyclic(&self) -> bool {
        READING.with(|stack| stack.borrow().last().is_some_and(|frame| frame.cyclic))
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        READING.with(|s| s.borrow_mut().pop());
    }
}

impl Theme {
    /// 设置设计变量。值可为常量、信号、派生闭包或另一个同类型的变量。
    /// 从当前主题派生的新主题继承已有定义，改写只影响新主题。
    pub fn token<T: Clone + 'static>(
        mut self,
        key: DesignToken<T>,
        value: impl IntoProp<T>,
    ) -> Self {
        self.data_mut()
            .tokens
            .0
            .insert(key.name, Rc::new(value.into_token_prop()));
        self
    }

    /// 获取指定名称和类型的变量。缺失、类型不匹配、直接绑定的信号已释放或循环引用时返回空值。
    /// 动态闭包内读取的其他变量使用调用位置的主题。
    pub fn token_value<T: Clone + 'static>(&self, name: &str) -> Option<T> {
        let entry = self.data.tokens.0.get(name)?;
        match entry.downcast_ref::<Prop<Option<T>>>()? {
            Prop::Static(v) => v.clone(),
            Prop::Dynamic(read) => {
                let frame = Reading::enter(Rc::as_ptr(entry).cast::<()>())?;
                let value = read();
                if frame.cyclic() {
                    None
                } else {
                    value
                }
            }
        }
    }
}
