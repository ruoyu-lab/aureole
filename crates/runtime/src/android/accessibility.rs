//! Android 读屏（TalkBack）：核心的无障碍树经 `accesskit_android::InjectingAdapter` 装到画面所在的视图上
//! （它带着编好的 Java 辅助类，给视图装上无障碍代理）。
//!
//! 读屏在系统的界面线程上问、在那里请求动作，树在框架的主线程上：第一次问整棵树时先回答"还没有"
//! （适配器先放一个占位），叫主线程建好整棵树推过去（[`AndroidAccessibility::activate`]）；之后核心的增量照常推。
//! 读屏请求的动作（点按、设值、滚动……）也转给主线程做。系统重建活动时视图换了，适配器跟着换（[`AndroidAccessibility::attach`]）。

use std::cell::RefCell;

use accesskit::{ActionHandler, ActionRequest, ActivationHandler, TreeUpdate};
use accesskit_android::InjectingAdapter;
use accesskit_android::jni as ak;
use jni::objects::GlobalRef;

use super::jni::{Msg, post};

struct Activation;

impl ActivationHandler for Activation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        post(Msg::AccessibilityActivate);
        None
    }
}

struct Actions;

impl ActionHandler for Actions {
    fn do_action(&mut self, request: ActionRequest) {
        post(Msg::AccessibilityAction(request));
    }
}

/// 装在视图上的适配器和那个视图（换了视图时重装）
#[derive(Default)]
pub(super) struct AndroidAccessibility {
    installed: RefCell<Option<(InjectingAdapter, GlobalRef)>>,
}

impl AndroidAccessibility {
    /// 给活动现在的视图装上适配器；已经装在这个视图上时什么都不做
    pub(super) fn attach(&self) {
        let Some(view) = platform::android::activity_view() else { return };
        let Some(raw_vm) = platform::android::java_vm_pointer() else { return };
        // SAFETY: 指针来自系统交来的 Java 虚拟机，进程活着它就在
        let vm = unsafe { ak::JavaVM::from_raw(raw_vm.cast()) };
        let mut installed = self.installed.borrow_mut();
        let result = vm.attach_current_thread(|env| -> ak::errors::Result<()> {
            // SAFETY: 两个都是全局引用的指针，在这次调用里一直有效；只拿来比较、当参数，不删
            let host = unsafe { ak::objects::JObject::from_raw(env, view.as_obj().as_raw()) };
            if let Some((_, old)) = installed.as_ref() {
                // SAFETY: 同上，旧视图的全局引用还拿着
                let old = unsafe { ak::objects::JObject::from_raw(env, old.as_obj().as_raw()) };
                if env.is_same_object(&old, &host)? {
                    return Ok(());
                }
            }
            // 旧的先拆（它在旧视图上卸掉代理），再装新的
            *installed = None;
            *installed = Some((InjectingAdapter::new(env, &host, Activation, Actions), view.clone()));
            Ok(())
        });
        if let Err(e) = result {
            tracing::warn!("读屏的适配器装不上：{e}");
        }
    }

    /// 释放代理及它持有的视图，不能等下次活动创建才放手。
    pub(super) fn detach(&self) {
        let old = self.installed.take();
        drop(old);
    }

    /// 读屏第一次问了：推整棵树（适配器这时从占位变成正式的）
    pub(super) fn activate(&self, full: TreeUpdate) {
        self.update(full);
    }

    /// 读屏开着时推增量（没开时适配器直接丢掉，不建树）
    pub(super) fn update(&self, update: TreeUpdate) {
        if let Some((adapter, _)) = self.installed.borrow_mut().as_mut() {
            adapter.update_if_active(|| update);
        }
    }
}
