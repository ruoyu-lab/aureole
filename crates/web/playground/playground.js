import { renderer } from "./preview.js";
import { catalog } from "./catalog.js";

const $ = selector => document.querySelector(selector);
const all = selector => [...document.querySelectorAll(selector)];
const icons = {
    menu:"M4 6h16M4 12h16M4 18h16", search:"M16 16l5 5M18 10a7.5 7.5 0 1 1-15 0a7.5 7.5 0 1 1 15 0",
    share:"M10 13a5 5 0 0 0 7 0l3-3a5 5 0 0 0-7-7l-2 2M14 11a5 5 0 0 0-7 0l-3 3a5 5 0 0 0 7 7l2-2",
    save:"M12 3v12m-5-5 5 5 5-5M4 15v5h16v-5", copy:"M9 9h11v12H9zM5 16H3V3h12v2",
    reset:"M4 4v6h6M4 10a8 8 0 1 1 1 7", fit:"M3 9V4h5m8 0h5v5m0 6v5h-5M8 20H3v-5",
    desktop:"M2 4h20v13H2zM8 21h8m-4-4v4", mobile:"M6 2h12v20H6zM11 18h2",
    info:"M12 11v6m0-10v.5M22 12a10 10 0 1 1-20 0a10 10 0 1 1 20 0",
    moon:"M20 15A9 9 0 0 1 9 4a9 9 0 1 0 11 11", open:"M14 3h7v7M10 14 21 3M18 13v7H4V6h7",
    close:"M6 6l12 12M18 6 6 18", button:"M3 7h18v10H3zM8 12h8", progress_bar:"M2 9h20v6H2zM4 12h9",
    counter:"M6 9V3m-3 3h6M15 18h6M5 19 19 5", text_field:"M3 7h18v10H3zM7 10v4",
    text_area:"M3 4h18v16H3zM7 9h10M7 14h6", number_field:"M2 4h20v16H2zM6 10l2-2v8m-2 0h4m4-6 2-2 2 2m-4 4 2 2 2-2",
    checkbox:"M3 3h18v18H3zM7 12l3 3 7-7", switch:"M8 6h8a6 6 0 0 1 0 12H8A6 6 0 0 1 8 6M18 12a2 2 0 1 1-4 0a2 2 0 1 1 4 0",
    slider:"M2 8h8m4 0h8M2 16h3m5 0h12M10 5v6M7 13v6",select:"M3 5h18v14H3zM8 10l4 4 4-4",
    segmented:"M2 6h20v12H2zM9 6v12M15 6v12",radio_group:"M10 7a3 3 0 1 1-6 0a3 3 0 1 1 6 0M10 17a3 3 0 1 1-6 0a3 3 0 1 1 6 0M14 7h6m-6 10h6",
    color_picker:"M4 20h4l11-11-4-4L4 16zM13 7l4 4",date_picker:"M4 5h16v16H4zM8 3v5m8-5v5M4 11h16",
    time_picker:"M21 12a9 9 0 1 1-18 0a9 9 0 1 1 18 0M12 7v6l4 2",text:"M5 7V4h14v3m-7-3v16m-4 0h8",
    row:"M3 4h7v16H3zM14 4h7v16h-7z",column:"M4 3h16v7H4zM4 14h16v7H4z",rect:"M4 4h16v16H4z",
    data_grid:"M3 4h18v16H3zM3 9h18M3 14h18M9 4v16M15 4v16",
    settings_panel:"M4 6h16M4 12h16M4 18h16M9 4v4M15 10v4M11 16v4",
    release_dialog:"M4 5h16v14H4zM8 9h8M8 13h5M15 15h2"
};
const i18n = {
    zh: {
        htmlLang: "zh-CN",
        home: "首页",
        docs: "文档",
        catalog: "组件目录",
        draft: "我的草稿",
        share: "复制链接",
        importBtn: "导入",
        exportBtn: "导出",
        switchLang: "EN",
        switchLangAria: "Switch to English",
        toDark: "切换深色外观",
        toLight: "切换浅色外观",
        searchPlaceholder: "搜索组件",
        help: "使用说明",
        copyToDraft: "复制到草稿",
        importFile: "导入文件",
        playIntro: "修改视图、样式或数据。草稿自动保存在当前设备。",
        fitWidth: "适应宽度",
        toggleCanvasTheme: "切换画布预览外观",
        resetPreview: "重置预览与代码",
        canvasAria: "交互预览",
        loading: "加载渲染器…",
        statusError: "请修正代码，保留上次可用画面",
        statusReady: ms => "实时预览 · " + ms + " ms",
        configTitle: "预览参数",
        undoParams: "还原初始参数",
        splitAria: "拖动调整预览与源码宽度",
        copyFile: "复制当前文件",
        codeAria: "源码",
        emptySearch: "没有匹配的组件。试试英文名称或清空搜索。",
        sampleCount: n => n + " 个示例",
        styleDrivenNote: "这个示例由样式驱动。选择 main.aurs 编辑颜色、间距和尺寸。",
        helpTitle: "从组件到代码",
        helpClose: "关闭",
        helpP1: ["在画布里直接操作控件。按住 ", "Alt", " 点击元素可跳到对应源码；编辑视图或样式会保留当前信号，修改参数则会重建画面。"],
        helpP2: "「我的草稿」保存在当前设备上。复制链接会把三个文件编码进地址片段，请勿写入敏感信息；也可导出为 JSON 文件备份。",
        helpP3: "预览数据支持字符串、数字、布尔值、颜色、时间、日期和示例动作。Rust 回调与自定义原生组件请在本地项目里验证。",
        importDraft: "导入草稿",
        loadFont: "加载本地字体",
        draftUnsaved: "本地草稿未保存，请导出文件",
        fileTooLarge: "文件过大",
        invalidFile: "文件格式错误或超出大小限制",
        linkTooLong: "分享链接过长",
        cannotReadDraft: "无法读取草稿或链接",
        confirmResetPlay: "将当前草稿重置为组件示例？",
        confirmReplaceDraft: "替换本地 Playground 草稿？可先导出保留副本。",
        cannotSaveDraft: "无法保存草稿，请使用导出",
        copied: "已复制",
        copyPrompt: "复制内容",
        sourceTooLong: "源码较长，请导出文件分享",
        exportTooLarge: "文件超过 500 KB，建议分开复制源码",
        pickJsonLimit: "请选择小于 500 KB 的 JSON 文件",
        confirmImportReplace: "用导入的内容替换本地草稿？",
        pickFontLimit: "请选择小于 64 MiB 的字体文件",
    },
    en: {
        htmlLang: "en",
        home: "Home",
        docs: "Docs",
        catalog: "Catalog",
        draft: "My draft",
        share: "Copy Link",
        importBtn: "Import",
        exportBtn: "Export",
        switchLang: "中文",
        switchLangAria: "切换至中文",
        toDark: "Switch to dark appearance",
        toLight: "Switch to light appearance",
        searchPlaceholder: "Search components",
        help: "Guide",
        copyToDraft: "Copy to draft",
        importFile: "Import File",
        playIntro: "Edit the view, styles, or preview state. Drafts stay saved on this device.",
        fitWidth: "Fit width",
        toggleCanvasTheme: "Toggle canvas preview theme",
        resetPreview: "Reset preview and code",
        canvasAria: "Interactive preview",
        loading: "Loading renderer…",
        statusError: "Fix the code — keeping last working frame",
        statusReady: ms => "Live preview · " + ms + " ms",
        configTitle: "Preview State",
        undoParams: "Reset preview state",
        splitAria: "Drag to resize preview and code editor",
        copyFile: "Copy active file",
        codeAria: "Source code",
        emptySearch: "No matching components. Try a different keyword or clear the filter.",
        sampleCount: n => n + (n === 1 ? " example" : " examples"),
        styleDrivenNote: "This example is driven by styles. Switch to main.aurs to edit colors, spacing, and sizing.",
        helpTitle: "From Component to Code",
        helpClose: "Close",
        helpP1: ["Interact directly with controls on the canvas. Hold ", "Alt", " and click an element to jump to its source; editing views or styles preserves live signals, while changing state rebuilds the view."],
        helpP2: "Your draft is stored on this device. Copy Link encodes all three files into the address fragment—avoid sensitive data—or export a JSON snapshot.",
        helpP3: "Preview state supports strings, numbers, booleans, colors, times, dates, and sample actions. Validate Rust callbacks and custom native elements in a local project.",
        importDraft: "Import draft",
        loadFont: "Load Local Font",
        draftUnsaved: "Local draft could not be saved — export the file instead",
        fileTooLarge: "File is too large",
        invalidFile: "Invalid file format or size limit exceeded",
        linkTooLong: "Shared link is too long",
        cannotReadDraft: "Could not load draft or shared link",
        confirmResetPlay: "Reset the current draft back to the component example?",
        confirmReplaceDraft: "Replace your local Playground draft? You can export a backup first.",
        cannotSaveDraft: "Could not save draft — use Export instead",
        copied: "Copied",
        copyPrompt: "Copy text",
        sourceTooLong: "Source is too long for a link — export a file instead",
        exportTooLarge: "File exceeds 500 KB — copy files individually",
        pickJsonLimit: "Choose a JSON file smaller than 500 KB",
        confirmImportReplace: "Replace your local draft with the imported file?",
        pickFontLimit: "Choose a font file smaller than 64 MiB",
    },
};
const appearanceKey = "aureole:appearance";
const localeKey = "aureole:locale";
const draftKey = "aureole.playground";
const offline = location.protocol === "file:";
if (offline) {
    document.body.classList.add("offline");
    $("#share").dataset.icon = "open";
    $("#brand").setAttribute("href", "./");
}
function icon(el, key) {
    const svg = document.createElementNS("http://www.w3.org/2000/svg","svg");
    svg.setAttribute("viewBox","0 0 24 24");
    svg.setAttribute("aria-hidden","true");
    const path = document.createElementNS(svg.namespaceURI,"path");
    path.setAttribute("d",icons[key] || icons.date_picker);
    svg.append(path);
    el.prepend(svg);
}
function setBtnText(selector, text) {
    const label = $(selector + " .btn-label");
    if (label) label.textContent = text;
    else $(selector).textContent = text;
}
function detectLocale() {
    const param = new URLSearchParams(location.search).get("lang");
    if (param === "en" || param === "zh") return param;
    try {
        const saved = localStorage.getItem(localeKey);
        if (saved === "en" || saved === "zh") return saved;
    } catch {}
    const lang = (navigator.languages?.[0] || navigator.language || "zh").toLowerCase();
    return lang.startsWith("zh") ? "zh" : "en";
}
let locale = detectLocale();
const dict = () => i18n[locale];
const itemLabel = item => locale === "en" ? item.labelEn : item.label;
const itemGroup = item => locale === "en" ? item.groupEn : item.group;
const itemDesc = item => locale === "en" ? item.descriptionEn : item.description;

all("[data-icon]").forEach(el => icon(el,el.dataset.icon));
const editor = $("#code"), search = $("#search");
const entry = id => catalog.find(item => item.id === id) || catalog[0];
const stringify = v => JSON.stringify(v,null,2);
const seed = item => ({id:item.id,source:item.source,style:item.style,state:stringify(item.values)});
let file = "source", doc, dark = document.documentElement.classList.contains("moonlit"), play = false, timer, toastTimer;
let lastStatus = null;
const revisions = new Map();

function syncPageThemeButton() {
    const isDark = document.documentElement.classList.contains("moonlit");
    const btn = $("#page-theme");
    const label = isDark ? dict().toLight : dict().toDark;
    btn.title = label;
    btn.setAttribute("aria-label", label);
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("aria-hidden", "true");
    if (isDark) {
        const c = document.createElementNS(svg.namespaceURI, "circle");
        c.setAttribute("cx", "12");
        c.setAttribute("cy", "12");
        c.setAttribute("r", "4");
        const p = document.createElementNS(svg.namespaceURI, "path");
        p.setAttribute("d", "M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41");
        svg.append(c, p);
    } else {
        const p = document.createElementNS(svg.namespaceURI, "path");
        p.setAttribute("d", "M20 15A9 9 0 0 1 9 4a9 9 0 1 0 11 11Z");
        svg.append(p);
    }
    btn.replaceChildren(svg);
}
function applyPageAppearance(enabled, persist) {
    document.documentElement.classList.toggle("moonlit", enabled);
    if (persist) {
        try { localStorage.setItem(appearanceKey, enabled ? "moonlit" : "day"); } catch {}
    }
    syncPageThemeButton();
    dark = enabled;
    $("#theme").setAttribute("aria-pressed", String(dark));
    if (doc) render();
}
function applyLocaleChrome() {
    const t = dict();
    document.documentElement.lang = t.htmlLang;
    const prefix = "/" + locale;
    if (!offline) {
        $("#brand").setAttribute("href", prefix + "/");
        $("#nav-home").setAttribute("href", prefix + "/");
        $("#nav-docs").setAttribute("href", prefix + "/docs/overview");
        $("#m-nav-home").setAttribute("href", prefix + "/");
        $("#m-nav-docs").setAttribute("href", prefix + "/docs/overview");
    }
    $("#nav-home").textContent = t.home;
    $("#nav-docs").textContent = t.docs;
    $("#m-nav-home").textContent = t.home;
    $("#m-nav-docs").textContent = t.docs;
    $("#menu").setAttribute("aria-label", t.catalog);
    $("#library").textContent = t.catalog;
    $("#play").textContent = t.draft;
    setBtnText("#share", offline ? t.importBtn : t.share);
    setBtnText("#download", t.exportBtn);
    $("#lang").textContent = t.switchLang;
    $("#lang").setAttribute("aria-label", t.switchLangAria);
    search.placeholder = t.searchPlaceholder;
    search.setAttribute("aria-label", t.searchPlaceholder);
    setBtnText("#help", t.help);
    const fitBtn = $('[data-width="0"]');
    fitBtn.title = t.fitWidth;
    fitBtn.setAttribute("aria-label", t.fitWidth);
    $("#theme").title = t.toggleCanvasTheme;
    $("#theme").setAttribute("aria-label", t.toggleCanvasTheme);
    $("#reset").title = t.resetPreview;
    $("#reset").setAttribute("aria-label", t.resetPreview);
    $("canvas").setAttribute("aria-label", t.canvasAria);
    $("#config-title").textContent = t.configTitle;
    $("#undo").title = t.undoParams;
    $("#undo").setAttribute("aria-label", t.undoParams);
    $("#split").setAttribute("aria-label", t.splitAria);
    $("#copy").title = t.copyFile;
    $("#copy").setAttribute("aria-label", t.copyFile);
    editor.setAttribute("aria-label", t.codeAria);
    $("#help-title").textContent = t.helpTitle;
    $("#help-close").setAttribute("aria-label", t.helpClose);
    const p1 = $("#help-p1");
    const k = document.createElement("kbd");
    k.textContent = t.helpP1[1];
    p1.replaceChildren(t.helpP1[0], k, t.helpP1[2]);
    $("#help-p2").textContent = t.helpP2;
    $("#help-p3").textContent = t.helpP3;
    setBtnText("#import", t.importDraft);
    setBtnText("#font", t.loadFont);
    syncPageThemeButton();
    if (lastStatus) status(lastStatus.problem, lastStatus.ms);
    else $("#status").textContent = t.loading;
    if (doc) {
        const item = entry(doc.id);
        $("#title").textContent = play ? t.draft : itemLabel(item);
        $("#intro").textContent = play ? t.playIntro : itemDesc(item);
        document.title = (play ? t.draft : itemLabel(item)) + " · Aureole Playground";
        setBtnText("#fork", play ? t.importFile : t.copyToDraft);
        sidebar(search.value);
        fields();
    }
}
$("#theme").setAttribute("aria-pressed", String(dark));
applyLocaleChrome();
try { localStorage.setItem(localeKey, locale); } catch {}
$("#page-theme").onclick = () => applyPageAppearance(!document.documentElement.classList.contains("moonlit"), true);
$("#lang").onclick = () => {
    locale = locale === "zh" ? "en" : "zh";
    try { localStorage.setItem(localeKey, locale); } catch {}
    if (!offline) {
        const url = new URL(location.href);
        if (locale === "en") url.searchParams.set("lang", "en");
        else url.searchParams.delete("lang");
        history.replaceState(null, "", url.pathname + url.search + url.hash);
    }
    applyLocaleChrome();
};
if (window.matchMedia) {
    window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", e => {
        try {
            if (!localStorage.getItem(appearanceKey)) applyPageAppearance(e.matches, false);
        } catch {}
    });
}

function toast(message) {
    $("#toast").textContent = message;
    $("#toast").hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => $("#toast").hidden = true, 2600);
}
function status(problem, ms) {
    lastStatus = { problem, ms };
    $(".stage").classList.toggle("invalid", !!problem);
    $(".problem").textContent = problem || "";
    $(".problem").hidden = !problem;
    $("#status").textContent = problem ? dict().statusError : dict().statusReady(Math.round(ms));
}
const preview = renderer($("canvas"), status, (location,event) => {
    const line = doc.source.slice(0,location.start).split("\n").length;
    $("#location").textContent = location.file+"  ·  L"+line;
    if (event.altKey) {
        switchFile("source");
        editor.focus();
        editor.setSelectionRange(location.start,location.end);
        editor.scrollTop = Math.max(0, (line - 3) * parseFloat(getComputedStyle(editor).lineHeight));
    }
});
function remember() {
    if (play) {
        try { localStorage.setItem(draftKey,JSON.stringify(doc)); } catch { toast(dict().draftUnsaved); }
    } else revisions.set(doc.id,doc);
}
function render(reset = false) {
    clearTimeout(timer);
    remember();
    $(".stage").classList.toggle("dark", dark);
    $(".paper").style.background = dark ? "#1e1e1e" : "#f6f7f9";
    preview.render({entry:"main.aur",files:{"main.aur":doc.source,"main.aurs":doc.style},state:doc.state,dark},reset);
}
function sidebar(needle = "") {
    const target = $("#items");
    target.replaceChildren();
    let current, count = 0;
    const q = needle.trim().toLowerCase();
    for (const item of catalog) {
        const hay = (item.id+" "+item.label+" "+item.labelEn+" "+item.group+" "+item.groupEn).toLowerCase();
        if (!hay.includes(q)) continue;
        const grp = itemGroup(item);
        if (grp !== current) {
            const h = document.createElement("h2");
            h.textContent = current = grp;
            target.append(h);
        }
        const button = document.createElement("button");
        button.textContent = itemLabel(item);
        button.dataset.kind = item.id;
        button.title = item.id;
        button.setAttribute("aria-current", String(doc.id === item.id && !play));
        icon(button,item.id);
        button.onclick = () => navigate(item.id);
        target.append(button);
        ++count;
    }
    if (!count) {
        const empty = document.createElement("p");
        empty.textContent = dict().emptySearch;
        target.append(empty);
    }
    $("#number").textContent = dict().sampleCount(count);
}
function fields() {
    const box = $("#fields");
    box.replaceChildren();
    let values;
    try { values = JSON.parse(doc.state); } catch { return; }
    if (!values || Array.isArray(values) || typeof values !== "object") return;
    for (const [key,v] of Object.entries(values)) {
        const kind = typeof v === "object" ? Object.keys(v || {})[0] : typeof v;
        const type = {string:"text",number:"number",boolean:"checkbox",color:"color",date:"date",time:"time",table:"number"}[kind];
        if (!type) continue;
        const label = document.createElement("label");
        const caption = document.createElement("span");
        const hint = document.createElement("small");
        const input = document.createElement("input");
        caption.textContent = key;
        hint.textContent = kind === "boolean" ? "bool" : kind === "table" ? "rows" : kind;
        input.type = type;
        input.setAttribute("aria-label",key);
        if (type === "checkbox") input.checked = v;
        else input.value = typeof v === "object" ? v[kind] : v;
        if (kind === "table") { input.min = "1"; input.max = "10000"; input.step = "100"; }
        else if (type === "number") input.step = "any";
        input.oninput = () => {
            if (!input.validity.valid) return;
            let next = type === "number" ? input.valueAsNumber : type === "checkbox" ? input.checked : input.value;
            if (typeof next === "number" && !Number.isFinite(next)) return;
            if (kind === "table") { next = Math.max(1, Math.min(10000, Math.round(next))); }
            values[key] = typeof v === "object" ? {[kind]:next} : next;
            doc.state = stringify(values);
            if (file === "state") { editor.value = doc.state; paintCode(); }
            render(kind === "table");
        };
        caption.append(hint);
        label.append(caption,input);
        box.append(label);
    }
    if (!box.children.length) {
        const note = document.createElement("p");
        note.textContent = dict().styleDrivenNote;
        box.append(note);
    }
}
function paintCode() {
    const value = editor.value;
    const re = /\/\/[^\n]*|"(?:[^"\\]|\\.)*"|#[0-9a-fA-F]{3,8}|\$[\w_]+|\b(?:true|false|use|if|else|for|in)\b|\b\d+(?:\.\d+)?(?:px|ms|%)?|\b\w+(?=\s*[(:.])/g;
    const nodes = document.createDocumentFragment();
    let start = 0;
    for (const m of value.matchAll(re)) {
        const word = m[0], token = document.createElement("span");
        token.className = word.startsWith("//") ? "comment" : word.startsWith('"') ? "str" : /^[#0-9$]/.test(word) ? "lit" : "name";
        token.textContent = word;
        nodes.append(value.slice(start,m.index),token);
        start=m.index+word.length;
    }
    nodes.append(value.slice(start)+"\n");
    $("#ink").replaceChildren(nodes);
    $("#lines").textContent = value.split("\n").map((_,i) => i+1).join("\n")+"\n";
    editor.onscroll();
}
editor.onscroll = () => {
    $("#ink").scrollTop = $("#lines").scrollTop = editor.scrollTop;
    $("#ink").scrollLeft = editor.scrollLeft;
};
editor.oninput = () => {
    doc[file] = editor.value;
    remember();
    paintCode();
    clearTimeout(timer);
    if (file === "state") fields();
    timer = setTimeout(() => render(),160);
};
editor.onkeydown = e => {
    if (e.key === "Tab" && !e.shiftKey) {
        e.preventDefault();
        editor.setRangeText("    ",editor.selectionStart,editor.selectionEnd,"end");
        editor.oninput();
    } else if ((e.metaKey || e.ctrlKey) && e.key === "Enter") { e.preventDefault(); render(); }
};
function switchFile(next) {
    file = next;
    all("[data-file]").forEach(el => el.setAttribute("aria-pressed",String(el.dataset.file===next)));
    editor.value = doc[next];
    editor.scrollTop = editor.scrollLeft = 0;
    paintCode();
}
all("[data-file]").forEach(el => el.onclick = () => switchFile(el.dataset.file));
function checked(raw) {
    if (raw.length > 500000) throw Error(dict().fileTooLarge);
    const value = JSON.parse(raw);
    if (!value || !["id","source","style","state"].every(k => typeof value[k] === "string" && value[k].length <= 64000)) throw Error(dict().invalidFile);
    return {id:entry(value.id).id,source:value.source,style:value.style,state:value.state};
}
function show(next, sandbox) {
    doc = next;
    play = sandbox;
    const item = entry(next.id);
    const t = dict();
    document.body.classList.toggle("play",play);
    $("#library").setAttribute("aria-pressed",String(!play));
    $("#play").setAttribute("aria-pressed",String(play));
    $("#title").textContent = play ? t.draft : itemLabel(item);
    $("#tag").textContent = item.id;
    $("#intro").textContent = play ? t.playIntro : itemDesc(item);
    document.title = (play ? t.draft : itemLabel(item)) + " · Aureole Playground";
    setBtnText("#fork", play ? t.importFile : t.copyToDraft);
    $("#location").textContent = "";
    sidebar(search.value);switchFile("source");fields();render(true);menu(false);
}
function route() {
    const hash = location.hash.slice(1);
    try {
        if (hash.startsWith("code=")) {
            if (hash.length > 16005) throw Error(dict().linkTooLong);
            const bytes = Uint8Array.from(atob(hash.slice(5)), c => c.charCodeAt(0));
            const shared = checked(new TextDecoder().decode(bytes));
            // 打开分享链接时保留原来的本地草稿，主动编辑后才接管。
            show(shared,false);
            return;
        }
        if (hash === "play") {
            let saved;
            try { saved = localStorage.getItem(draftKey); } catch {}
            show(saved ? checked(saved) : seed(catalog[0]),true);
        } else {
            const item = entry(hash);
            show(revisions.get(item.id) || seed(item),false);
        }
    } catch(e) { show(seed(catalog[0]),false);toast(dict().cannotReadDraft); }
}
function navigate(hash) {
    if (location.hash === "#"+hash) route();
    else location.hash = hash;
}
function menu(open) {
    $("aside").classList.toggle("open",open);
    $("#menu").setAttribute("aria-expanded", String(open));
}
$("#menu").onclick = () => menu(!$("aside").classList.contains("open"));
$("main").addEventListener("pointerdown",()=>menu(false));
window.addEventListener("hashchange", route);
search.oninput = () => sidebar(search.value);
window.onkeydown = event => {
    if (event.key === "Escape") menu(false);
    if (event.key === "/" && !["INPUT","TEXTAREA","CANVAS"].includes(event.target.tagName)) {
        event.preventDefault();menu(true);search.focus();
    }
};
$("#theme").onclick = e => {
    dark = !dark;
    e.currentTarget.setAttribute("aria-pressed",String(dark)); render();
};
all("[data-width]").forEach(el => el.onclick = () => {
    all("[data-width]").forEach(b => b.setAttribute("aria-pressed", String(b===el)));
    $(".paper").style.width = Number(el.dataset.width) ? el.dataset.width+"px" : "100%";
});
new ResizeObserver(([r]) => {
    $("#dimensions").textContent = Math.round(r.contentRect.width)+" × "+Math.round(r.contentRect.height);
}).observe($("canvas"));
const work = $(".work"), split = $("#split");
function resizeCode(clientX) {
    const rect = work.getBoundingClientRect();
    const min = 280;
    if (rect.width <= min * 2 + 1) return;
    const width = Math.min(rect.width - min - 1, Math.max(min, rect.right - clientX));
    work.style.setProperty("--code-w", (width / rect.width * 100).toFixed(3) + "%");
}
split.onpointerdown = e => {
    if (e.button !== 0) return;
    e.preventDefault();
    split.setPointerCapture(e.pointerId);
    document.body.classList.add("resizing");
};
split.onpointermove = e => {
    if (split.hasPointerCapture(e.pointerId)) resizeCode(e.clientX);
};
function endResize(e) {
    if (split.hasPointerCapture(e.pointerId)) split.releasePointerCapture(e.pointerId);
    document.body.classList.remove("resizing");
}
split.onpointerup = split.onpointercancel = endResize;
split.ondblclick = () => work.style.removeProperty("--code-w");
split.onkeydown = e => {
    if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
    e.preventDefault();
    const rect = $(".code").getBoundingClientRect();
    resizeCode(rect.left + (e.key === "ArrowLeft" ? -24 : 24));
};
$("#reset").onclick = () => {
    if (play && !confirm(dict().confirmResetPlay)) return;
    show(seed(entry(doc.id)),play);
};
$("#undo").onclick = () => { doc.state = stringify(entry(doc.id).values); fields(); switchFile(file); render(true); };
$("#help").onclick = () => $("dialog").showModal();
$("dialog").onclick = e => { if (e.target === e.currentTarget) e.currentTarget.close(); };
$("#library").onclick = () => navigate(doc.id);
$("#play").onclick = () => navigate("play");
$("#fork").onclick = () => {
    if (play) return $("#file").click();
    try {
        const saved = localStorage.getItem(draftKey);
        if (saved && saved !== JSON.stringify(doc) && !confirm(dict().confirmReplaceDraft)) return;
        localStorage.setItem(draftKey,JSON.stringify(doc));
        navigate("play");
    } catch { toast(dict().cannotSaveDraft); }
};
async function copy(text) {
    try { await navigator.clipboard.writeText(text); toast(dict().copied); }
    catch { prompt(dict().copyPrompt,text); }
}
$("#copy").onclick = () => copy(editor.value);
$("#share").onclick = () => {
    if (offline) return $("#file").click();
    const bytes = new TextEncoder().encode(JSON.stringify(doc));
    if (bytes.length>12000) return toast(dict().sourceTooLong);
    copy(location.href.split("#")[0]+"#code="+btoa(String.fromCharCode(...bytes)));
};
$("#download").onclick = () => {
    const data = new Blob([stringify(doc)],{type:"application/json"});
    if (data.size > 500000) return toast(dict().exportTooLarge);
    const a = document.createElement("a");
    a.href = URL.createObjectURL(data);
    a.download = doc.id+".aureole.json";
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href),1000);
};
$("#import").onclick = () => $("#file").click();
$("#file").onchange = async e => {
    try {
        const picked = e.target.files[0];
        if (!picked || picked.size>500000) throw Error(dict().pickJsonLimit);
        const next = checked(await picked.text());
        if (localStorage.getItem(draftKey) && !confirm(dict().confirmImportReplace)) return;
        localStorage.setItem(draftKey,JSON.stringify(next));
        $("dialog").close();navigate("play");
    } catch (error) { toast(String(error)); }
    finally { e.target.value = ""; }
};
$("#font").onclick = () => $("#typeface").click();
$("#typeface").onchange = async e => {
    try {
        const font = e.target.files[0];
        if (!font || font.size > 64*1024*1024) throw Error(dict().pickFontLimit);
        await preview.font(await font.arrayBuffer());
        $("dialog").close();
        render(true);
    }
    catch (error) { toast(String(error)); }
};
const scrollTimers = new Map();
window.addEventListener("scroll", e => {
    const el = e.target === document || e.target === window ? document.documentElement : e.target instanceof HTMLElement ? e.target : null;
    if (!el) return;
    el.classList.add("is-scrolling");
    clearTimeout(scrollTimers.get(el));
    scrollTimers.set(el, setTimeout(() => { el.classList.remove("is-scrolling"); scrollTimers.delete(el); }, 800));
}, { capture: true, passive: true });
window.addEventListener("pointermove", e => {
    const near = window.innerWidth - e.clientX <= 16;
    if (near) document.documentElement.classList.add("edge-scroll");
    else if (e.buttons === 0 && window.innerWidth - e.clientX > 24) document.documentElement.classList.remove("edge-scroll");
}, { passive: true });
document.documentElement.addEventListener("pointerleave", () => {
    document.documentElement.classList.remove("edge-scroll");
}, { passive: true });
route();
