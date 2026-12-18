//! 页面里的 `window.aureole`（桌面的 CEF 和手机的系统网页组件共用同一份，页面上的接口一样）。

/// 建 `window.aureole` 和内部函数的脚本：参数是三个发送函数，返回内部函数
pub(crate) const BRIDGE: &str = r#"(function (post, invoke, finished) {
  'use strict';
  const stringify = JSON.stringify, parse = JSON.parse;
  const resolve = Promise.resolve.bind(Promise);
  const then = Function.prototype.call.bind(Promise.prototype.then);
  const PromiseType = Promise, ErrorType = Error, freeze = Object.freeze, create = Object.create;
  const later = typeof setTimeout === 'function' ? setTimeout : (f) => f();
  const encode = (value) => {
    const text = stringify(value === undefined ? null : value);
    return text === undefined ? 'null' : text;
  };
  const describe = (error) => {
    if (error !== null && typeof error === 'object' && typeof error.message === 'string') {
      return typeof error.name === 'string' && error.name !== 'Error' ? error.name + ': ' + error.message : error.message;
    }
    try { return String(error); } catch (_) { return 'error'; }
  };
  const messageListeners = [];
  const eventListeners = create(null);
  const pending = create(null);
  let next = 1;
  const listenersOf = (type, make) => {
    if (type === 'message') return messageListeners;
    if (!eventListeners[type] && make) eventListeners[type] = [];
    return eventListeners[type];
  };
  const dispatch = (list, event) => {
    const copy = list.slice();
    for (let i = 0; i < copy.length; i++) {
      try { copy[i].call(bridge, event); } catch (error) { later(() => { throw error; }); }
    }
  };
  const bridge = {
    onmessage: null,
    postMessage(value) { post(encode(value)); },
    invoke(name, arg) {
      return new PromiseType((ok, fail) => {
        const id = next++;
        pending[id] = [ok, fail];
        try { invoke(id, String(name), encode(arg)); } catch (error) { delete pending[id]; fail(error); }
      });
    },
    addEventListener(type, listener) {
      if (typeof listener !== 'function') return;
      const list = listenersOf(String(type), true);
      if (list.indexOf(listener) < 0) list.push(listener);
    },
    removeEventListener(type, listener) {
      const list = listenersOf(String(type), false);
      const index = list ? list.indexOf(listener) : -1;
      if (index >= 0) list.splice(index, 1);
    },
  };
  Object.defineProperty(window, 'aureole', { value: bridge, enumerable: false, configurable: false, writable: false });
  return {
    deliver(type, json) {
      const event = freeze({ type: type || 'message', data: parse(json) });
      if (!type) {
        if (typeof bridge.onmessage === 'function') {
          try { bridge.onmessage(event); } catch (error) { later(() => { throw error; }); }
        }
        dispatch(messageListeners, event);
      } else if (eventListeners[type]) {
        dispatch(eventListeners[type], event);
      }
    },
    settle(id, ok, text) {
      const entry = pending[id];
      if (!entry) return;
      delete pending[id];
      if (ok) entry[0](parse(text)); else entry[1](new ErrorType(text));
    },
    evaluate(id, value) {
      then(resolve(value), (result) => {
        let text;
        try { text = encode(result); } catch (error) { finished(id, false, describe(error)); return; }
        finished(id, true, text);
      }, (error) => finished(id, false, describe(error)));
    },
  };
})"#;
