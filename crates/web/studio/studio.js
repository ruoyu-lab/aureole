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
function icon(el, key) {
    const svg = document.createElementNS("http://www.w3.org/2000/svg","svg");
    svg.setAttribute("viewBox","0 0 24 24");
    svg.setAttribute("aria-hidden","true");
    const path = document.createElementNS(svg.namespaceURI,"path");
    path.setAttribute("d",icons[key] || icons.date_picker);
    svg.append(path);
    el.prepend(svg);
}
const offline = location.protocol === "file:";
if (offline) {
    $("#share").textContent = "导入";
    $("#share").dataset.icon = "open";
}
all("[data-icon]").forEach(el => icon(el,el.dataset.icon));
const editor = $("#code"), search = $("#search");
const entry = id => catalog.find(item => item.id === id) || catalog[0];
const draftKey = "aureole.playground";
const stringify = v => JSON.stringify(v,null,2);
const seed = item => ({id:item.id,source:item.source,style:item.style,state:stringify(item.values)});
let file = "source", doc, dark = false, play = false, timer, toastTimer;
const revisions = new Map();
function toast(message) {
    $("#toast").textContent = message;
    $("#toast").hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => $("#toast").hidden = true, 2600);
}
function status(problem, ms) {
    $(".stage").classList.toggle("invalid", !!problem);
    $(".problem").textContent = problem || "";
    $(".problem").hidden = !problem;
    $("#status").textContent = problem ? "请修正代码，保留上次可用画面" : "实时预览 · " + Math.round(ms) + " ms";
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
        try { localStorage.setItem(draftKey,JSON.stringify(doc)); } catch { toast("本地草稿未保存，请导出文件"); }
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
    for (const item of catalog) {
        if (!((item.id+" "+item.label+" "+item.group).toLowerCase().includes(needle.trim().toLowerCase()))) continue;
        if (item.group !== current) {
            const h = document.createElement("h2");
            h.textContent = current = item.group;
            target.append(h);
        }
        const button = document.createElement("button");
        button.textContent = item.label;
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
        empty.textContent = "没有匹配的组件。试试英文名称或清空搜索。";
        target.append(empty);
    }
    $("#number").textContent = count+" 个示例";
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
        note.textContent = "这个示例由样式驱动。选择 main.aurs 编辑颜色、间距和尺寸。";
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
    if (raw.length > 500000) throw Error("文件过大");
    const value = JSON.parse(raw);
    if (!value || !["id","source","style","state"].every(k => typeof value[k] === "string" && value[k].length <= 64000)) throw Error("文件格式错误或超出大小限制");
    return {id:entry(value.id).id,source:value.source,style:value.style,state:value.state};
}
function show(next, sandbox) {
    doc = next;
    play = sandbox;
    const item = entry(next.id);
    document.body.classList.toggle("play",play);
    $("#library").setAttribute("aria-pressed",String(!play));
    $("#play").setAttribute("aria-pressed",String(play));
    $("#title").textContent = play ? "Playground" : item.label;
    $("#tag").textContent = item.id;
    $("#intro").textContent = play ? "修改视图、样式或数据。草稿自动保存在当前设备。" : item.description;
    document.title = (play?"Playground":item.label)+" · Aureole Studio";
    $("#fork").lastChild.textContent = play ? "导入文件" : "在 Playground 打开";
    $("#location").textContent = "";
    sidebar(search.value);switchFile("source");fields();render(true);menu(false);
}
function route() {
    const hash = location.hash.slice(1);
    try {
        if (hash.startsWith("code=")) {
            if (hash.length > 16005) throw Error("分享链接过长");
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
    } catch(e) { show(seed(catalog[0]),false);toast("无法读取草稿或链接"); }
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
    if (play && !confirm("将当前草稿重置为组件示例？")) return;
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
        if (saved && saved !== JSON.stringify(doc) && !confirm("替换本地 Playground 草稿？可先导出保留副本。")) return;
        localStorage.setItem(draftKey,JSON.stringify(doc));
        navigate("play");
    } catch { toast("无法保存草稿，请使用导出"); }
};
async function copy(text) {
    try { await navigator.clipboard.writeText(text); toast("已复制"); }
    catch { prompt("复制内容",text); }
}
$("#copy").onclick = () => copy(editor.value);
$("#share").onclick = () => {
    if (offline) return $("#file").click();
    const bytes = new TextEncoder().encode(JSON.stringify(doc));
    if (bytes.length>12000) return toast("源码较长，请导出文件分享");
    copy(location.href.split("#")[0]+"#code="+btoa(String.fromCharCode(...bytes)));
};
$("#download").onclick = () => {
    const data = new Blob([stringify(doc)],{type:"application/json"});
    if (data.size > 500000) return toast("文件超过 500 KB，建议分开复制源码");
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
        if (!picked || picked.size>500000) throw Error("请选择小于 500 KB 的 JSON 文件");
        const next = checked(await picked.text());
        if (localStorage.getItem(draftKey) && !confirm("用导入的内容替换本地草稿？")) return;
        localStorage.setItem(draftKey,JSON.stringify(next));
        $("dialog").close();navigate("play");
    } catch (error) { toast(String(error)); }
    finally { e.target.value = ""; }
};
$("#font").onclick = () => $("#typeface").click();
$("#typeface").onchange = async e => {
    try {
        const font = e.target.files[0];
        if (!font || font.size > 64*1024*1024) throw Error("请选择小于 64 MiB 的字体文件");
        await preview.font(await font.arrayBuffer());
        $("dialog").close();
        render(true);
    }
    catch (error) { toast(String(error)); }
};
route();
