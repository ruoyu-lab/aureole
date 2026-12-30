// 文档线程拥有原生输入与剪贴板事件。辅助树只使用字符串属性，不解析应用提供的标记。
const webRoles = {
    Button: "button", DefaultButton: "button", CheckBox: "checkbox", Switch: "switch",
    RadioButton: "radio", RadioGroup: "radiogroup", Link: "link", Slider: "slider",
    SpinButton: "spinbutton", SearchInput: "searchbox", TextInput: "textbox",
    MultilineTextInput: "textbox", PasswordInput: "textbox", Label: "none", Image: "img",
    List: "list", ListItem: "listitem", ListBox: "listbox", Option: "option", ListBoxOption: "option",
    Tab: "tab", TabList: "tablist", TabPanel: "tabpanel", Table: "table", Grid: "grid",
    RowGroup: "rowgroup", Row: "row", Cell: "cell", GridCell: "gridcell", ColumnHeader: "columnheader", RowHeader: "rowheader",
    ProgressIndicator: "progressbar", Dialog: "dialog", Alert: "alert", Status: "status",
    Menu: "menu", MenuItem: "menuitem", Heading: "heading", Group: "group", Window: "group",
    ComboBox: "combobox", Tree: "tree", TreeItem: "treeitem", Toolbar: "toolbar",
};
function aria(element, key, value) {
    if (value == null) element.removeAttribute(key);
    else if (element.getAttribute(key) !== String(value)) element.setAttribute(key, value);
}

let nextTree = 0;
export function bindDocument(canvas, input, on, preventDefault) {
    const prefix = `aureole-${++nextTree}-`;
    const tree = document.createElement("div");
    tree.style.cssText = "position:fixed;top:0;left:0;width:1px;height:1px;overflow:hidden;clip-path:inset(50%);pointer-events:none";
    tree.dataset.aureoleTree = "";
    const proxy = document.createElement("textarea");
    proxy.tabIndex = -1;
    proxy.autocomplete = "off";
    proxy.autocapitalize = "off";
    proxy.spellcheck = false;
    proxy.style.cssText = "position:fixed;opacity:0;pointer-events:none;width:1px;height:1px;resize:none;border:0;padding:0;font-size:16px;overflow:hidden";
    proxy.setAttribute("aria-label", "Text input");
    proxy.hidden = true;
    canvas.after(proxy, tree);
    const nodes = new Map();
    const apple = /Mac|iPhone|iPad|iPod/i.test(navigator.userAgent);
    let root, focus, ime, selection = "", composing = false, suppressed = null;
    let syncing = false, mirrored, copyAt = -1, copyTimer;
    let blurred = false, visible = true;
    // pagehide、切出窗口和本页内转移焦点可以分别发生。代理输入必须同时满足这三项。
    const accepts = () => visible && !blurred && inside(document.activeElement);
    const editingProxy = () => visible && !blurred && !proxy.hidden && document.activeElement === proxy;
    // 与原生输入区共享的那个节点只读一次。焦点移动时恢复旧节点的可见性。
    function mirror(owner) {
        if (mirrored && mirrored !== owner) aria(mirrored.el, "aria-hidden", mirrored.data.hidden || null);
        mirrored = owner;
        if (owner) aria(owner.el, "aria-hidden", true);
    }
    const inside = e => e === canvas || e === proxy || tree.contains(e);
    const moveFocus = el => {
        if (document.activeElement === el) return;
        syncing = true;
        try { el.focus({preventScroll: true}); } finally { syncing = false; }
    };
    function applyNode(n) {
        let entry = nodes.get(n.id);
        if (!entry) {
            const el = document.createElement("div");
            el.dataset.aureoleId = n.id;
            el.id = prefix + n.id;
            entry = { el };
            nodes.set(n.id, entry);
        }
        entry.data = n;
        const { el } = entry;
        const role = webRoles[n.role];
        aria(el, "role", role);
        aria(el, "tabindex", n.focusable || n.click ? -1 : null);
        aria(el, "aria-label", n.label);
        aria(el, "aria-description", n.description);
        aria(el, "aria-checked", n.checked);
        aria(el, "aria-selected", n.selected);
        aria(el, "aria-expanded", n.expanded);
        aria(el, "aria-rowcount", n.rowCount);
        aria(el, "aria-colcount", n.columnCount);
        aria(el, "aria-rowindex", n.rowIndex);
        aria(el, "aria-colindex", n.columnIndex);
        aria(el, "aria-sort", n.sort);
        aria(el, "aria-activedescendant", n.active == null ? null : prefix + n.active);
        aria(el, "aria-hidden", n.hidden || n.role === "TextRun" || null);
        aria(el, "aria-disabled", n.disabled || null);
        aria(el, "aria-valuenow", n.number);
        aria(el, "aria-valuemin", n.min);
        aria(el, "aria-valuemax", n.max);
        aria(el, "aria-live", n.live?.toLowerCase());
        if (!n.children.length) {
            const text = n.role === "PasswordInput" ? "" : (n.value ?? (n.role === "Label" ? n.label : "")) || "";
            if (el.childElementCount || el.textContent !== text) el.textContent = text;
        }
    }
    // 父节点的 children 给出完整顺序，增量中未提到的子树仍然有效。
    function reconcile() {
        const seen = new Set();
        function visit(parent, ids) {
            let next = parent.firstChild;
            for (const id of ids) {
                const item = nodes.get(id);
                if (!item || seen.has(id)) continue;
                seen.add(id);
                if (item.el !== next) parent.insertBefore(item.el, next);
                next = item.el.nextSibling;
                if (item.data.children.length) visit(item.el, item.data.children);
            }
            while (next) { const old = next; next = old.nextSibling; old.remove(); }
        }
        visit(tree, [root]);
        for (const id of nodes.keys()) if (!seen.has(id)) nodes.delete(id);
    }

    function position() {
        if (!ime) return;
        const box = canvas.getBoundingClientRect();
        const x = box.left + ime.x * box.width / Math.max(1, canvas.clientWidth);
        const y = box.top + ime.y * box.height / Math.max(1, canvas.clientHeight);
        proxy.style.left = Math.max(0, Math.min(innerWidth - 1, x)) + "px";
        proxy.style.top = Math.max(0, Math.min(innerHeight - 1, y)) + "px";
        proxy.style.height = Math.max(1, ime.height) + "px";
    }
    on(window, "scroll", position, true);
    on(window, "resize", position);
    function update(raw) {
        const data = JSON.parse(raw);
        if (data.root != null) root = data.root;
        if (data.focus != null) focus = data.focus;
        for (const node of data.nodes) applyNode(node);
        if (data.nodes.length) reconcile();
        ime = data.ime;
        selection = data.selection;
        if (!ime || data.reset) {
            composing = false;
            suppressed = null;
            proxy.value = "";
        }
        const active = document.activeElement;
        const owner = nodes.get(focus);
        const editing = ime && owner && ["TextInput", "MultilineTextInput", "PasswordInput", "SearchInput"].includes(owner.data.role);
        mirror(editing ? owner : null);
        if (ime) {
            proxy.hidden = false;
            proxy.inputMode = ime.mode === "password" ? "text" : ime.mode;
            proxy.setAttribute("aria-label", owner?.data.label || "Text input");
            if (!composing && ime.mode !== "password" && owner) {
                const text = owner.el.textContent;
                if (proxy.value !== text) proxy.value = text;
            }
            position();
            if (inside(active)) moveFocus(proxy);
        } else {
            if (inside(active)) moveFocus(owner?.data.focusable ? owner.el : canvas);
            proxy.hidden = true;
        }
    }
    function handleKey(e) {
        if (!accepts() || e.isComposing || composing || e.keyCode === 229) return;
        const down = e.type === "keydown";
        const lower = e.key.toLowerCase();
        const shortcut = (e.metaKey || e.ctrlKey) && !e.altKey;
        if (shortcut && ["c", "x", "v"].includes(lower)) {
            if (down && !ime && lower === "c") {
                const stamp = performance.now();
                clearTimeout(copyTimer);
                copyTimer = setTimeout(() => {
                    if (!accepts() || copyAt >= stamp) return;
                    const copied = input("copy");
                    if (typeof copied === "string" && copied) {
                        navigator.clipboard?.writeText(copied).catch(() => {});
                    }
                }, 0);
            }
            return;
        }
        const mapPrimary = apple && e.metaKey && !e.ctrlKey && !e.altKey && ["a", "z", "y"].includes(lower);
        const bits = e.shiftKey | ((mapPrimary || e.ctrlKey) << 1) | (e.altKey << 2) | ((!mapPrimary && e.metaKey) << 3);
        const handled = input("key", e.key, down, bits);
        // Worker 无法同步判断是否消费。原生编辑区避免按键与 beforeinput 重复插入。
        if (handled ?? (preventDefault(e) || (ime && !shortcut && (Array.from(e.key).length === 1 ||
            ["Backspace", "Delete", "ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End"].includes(e.key))))) {
            e.preventDefault();
        }
    }
    function resetInput() {
        clearTimeout(copyTimer);
        if (composing) {
            composing = false;
            proxy.value = "";
            input("preedit", "");
        }
        selection = "";
        suppressed = null;
    }
    // 切到别的窗口不会触发元素的 focusout。结束旧的组字，忽略迟到的提交。
    on(window, "blur", () => {
        blurred = true;
        resetInput();
        if (inside(document.activeElement)) input("focus", false);
    });
    on(window, "focus", () => {
        blurred = false;
        if (accepts()) input("focus", true);
    });
    for (const el of [canvas, proxy, tree]) {
        on(el, "focusin", e => {
            if (syncing) return;
            if (!inside(e.relatedTarget)) input("focus", true);
            if (el === tree && e.target.dataset.aureoleId) input("accessibility_action", e.target.dataset.aureoleId, "focus");
        });
        on(el, "focusout", e => {
            if (!syncing && !inside(e.relatedTarget)) {
                resetInput();
                input("focus", false);
            }
        });
        on(el, "keydown", handleKey);
        on(el, "keyup", handleKey);
    }
    on(tree, "click", e => {
        const item = e.target.closest("[data-aureole-id]");
        for (let el = item; el && el !== tree; el = el.parentElement) {
            const node = nodes.get(el.dataset.aureoleId)?.data;
            if (!node?.click) continue;
            if (!node.disabled) {
                moveFocus(canvas);
                input("focus", true);
                if (node.focusable) input("accessibility_action", node.id, "focus");
                input("accessibility_action", node.id, "click");
            }
            break;
        }
    });
    on(proxy, "compositionstart", () => {
        if (!editingProxy()) return;
        composing = true;
        suppressed = null;
    });
    on(proxy, "compositionupdate", e => {
        if (composing && editingProxy()) input("preedit", e.data ?? "");
    });
    on(proxy, "compositionend", e => {
        if (!composing || !editingProxy()) return;
        composing = false;
        const text = e.data ?? "";
        input("preedit", "");
        if (text) input("commit", text);
        proxy.value = "";
        suppressed = text;
        setTimeout(() => { suppressed = null; }, 0);
    });
    on(proxy, "beforeinput", e => {
        if (!editingProxy()) return e.preventDefault();
        if (composing || e.isComposing) return;
        if (e.inputType === "insertCompositionText" || e.inputType === "insertFromComposition" || e.inputType === "insertFromPaste") {
            e.preventDefault();
            return;
        }
        if (e.inputType === "insertText" || e.inputType === "insertReplacementText") {
            if (e.data && e.data !== suppressed) input("commit", e.data);
        } else {
            const key = { deleteContentBackward: "Backspace", deleteContentForward: "Delete", insertLineBreak: "Enter", insertParagraph: "Enter" }[e.inputType];
            if (key) { input("key", key, true, 0); input("key", key, false, 0); }
        }
        e.preventDefault();
    });
    on(proxy, "input", () => { if (!composing) proxy.value = ""; });
    for (const el of [canvas, proxy, tree]) {
        for (const kind of ["copy", "cut"]) on(el, kind, e => {
            if (!accepts()) return;
            if (el === proxy || ime) {
                if (el !== proxy) return;
                // 原生输入区只是窗口代理，绝不能让默认剪切误删它持有的快照。
                e.preventDefault();
                if (!selection || !e.clipboardData || composing || ime?.mode === "password") return;
                e.clipboardData.setData("text/plain", selection);
                if (kind === "cut") input("cut", selection);
                return;
            }
            if (kind !== "copy" || !e.clipboardData) return;
            copyAt = performance.now();
            const copied = input("copy");
            if (typeof copied === "string" && copied) {
                e.clipboardData.setData("text/plain", copied);
                e.preventDefault();
            }
        });
        on(el, "paste", e => {
            if (!accepts() || !e.clipboardData || composing) return;
            const value = e.clipboardData.getData("text/plain");
            if (el === proxy || ime) {
                if (el !== proxy) return;
                if (value) input("commit", value);
                e.preventDefault();
                return;
            }
            if (value) {
                input("paste", value);
                e.preventDefault();
            }
        });
    }
    return {
        update,
        ownsFocus: () => inside(document.activeElement),
        setVisible(value) {
            visible = value;
            if (!value) resetInput();
        },
        dispose() {
            visible = false;
            clearTimeout(copyTimer);
            tree.remove();
            proxy.remove();
            nodes.clear();
        },
    };
}
