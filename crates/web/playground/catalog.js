// 每个条目直接给出能运行的声明式源码。参数只改变预览数据，绑定始终由视图本身处理。
const actions = { count: 0, add: {increment:"count"}, reset: {reset:"count"} };
const primary = `.primary {
    background: $accent;
    border_color: $accent;
    color: $on_accent;
    radius: 8px;
    padding_x: 18px;
    height: 36px;
    transition: background 140ms ease_out;
    &:hover { background: $accent_hover; border_color: $accent_hover; }
    &:pressed { background: $accent_pressed; border_color: $accent_pressed; }
}`;
const cardStyles = `.card {
    width: 376px;
    background: $surface;
    border: 1px $line;
    radius: 14px;
    padding: 20px;
    gap: 14px;
    align: stretch;
    shadow: 0px 8px 24px rgba(0, 0, 0, 0.08);
}
.spread { justify: space_between; align: center; }
.card_title { font_size: 14px; font_weight: bold; color: $text; }
.card_sub { font_size: 12px; color: $muted; }
.field_label { font_size: 13px; font_weight: bold; color: $text; }
.sep { height: 1px; background: $line; }`;
const choice = '["Day", "Week", "Month"]';
const groupEnMap = {
    "操作与反馈": "Actions & Feedback",
    "输入与选择": "Inputs & Selection",
    "布局与排版": "Layout & Typography",
    "进阶示例": "Advanced Examples",
};
const specs = [
    ["操作与反馈", "button", "按钮", "Button",
        "触发一次操作。试着点击按钮，再调整它的文案和禁用状态。",
        "Trigger an action. Click the button, then tweak its caption and disabled state.",
        'button.primary("{caption}", on_click: add, disabled: locked, name: "add")\n    text.note("Pressed {count} times")',
        {caption:"Add to list", locked:false, count:0, add:actions.add}, primary],
    ["操作与反馈", "progress_bar", "进度条", "Progress Bar",
        "滑动下方的滑块，观察两个控件如何共享同一个值。",
        "Drag the slider below to watch both controls share one reactive value.",
        'progress_bar(level, width: 236)\n    slider(level, width: 236, step: 0.05)',{level:0.64}],
    ["操作与反馈", "counter", "计数器", "Counter",
        "多个动作可以读写同一个信号。修改样式时保留当前计数。",
        "Multiple actions read and write one signal. Editing styles preserves the live count.",
        'text.total("{count}")\n    row(gap: 10) {\n        button("Reset", on_click: reset)\n        button.primary("Add one", on_click: add)\n    }',actions,
        primary+'\n.total { font_size: 44px; font_weight: bold; }'],
    ["输入与选择", "text_field", "单行输入", "Text Field",
        "编辑文本时，下方的内容跟随变化。",
        "Edit the text and watch the greeting below update immediately.",
        'text_field(query, name: "query", width: 236, placeholder: "Your name")\n    text.note("Hello, {query}")',{query:"Morgan"}],
    ["输入与选择", "text_area", "多行输入", "Text Area",
        "多行笔记支持换行、选择和键盘编辑。",
        "Multi-line editor supporting line breaks, text selection, and keyboard editing.",
        'text_area(notes, name: "notes", width: 260, height: 110)\n    button("Clear", on_click: clear)',{notes:"Design review\nUpdate the release notes", clear:{clear:"notes"}}],
    ["输入与选择", "number_field", "数字输入", "Number Field",
        "点击右侧上下箭头或按 ↑ ↓ 调整数值。试试在视图中加上 .sides 类。",
        "Click the stepper arrows or press Up/Down to adjust. Try adding the .sides class.",
        'number_field(qty, min: 1, max: 40, step: 1, width: 168)\n    text.note("Seats: {qty}")',{qty:{number:4}},`/* 试试把 number_field(...) 改为 number_field.sides(...) */
.sides::layout {
    columns: auto min_max(0, 1fr) auto;
    rows: 1fr;
    grid_areas: "decrease field increase";
}
.sides::field { text_align: center; }
.sides::increase_icon { path: "M2 6 H10 M6 2 V10"; }
.sides::decrease_icon { path: "M2 6 H10"; }`],
    ["输入与选择", "checkbox", "复选框", "Checkbox",
        "切换选中状态，确认按钮会随之启用。",
        "Toggle the checkbox to enable or disable the continue button.",
        'checkbox(accepted, label: "Accept terms")\n    button("Continue", disabled: !accepted, on_click: add)\n    text.note("Submitted: {count}")',
        {accepted:false, count:0, add:actions.add}],
    ["输入与选择", "switch", "开关", "Switch",
        "开关和说明文字共用布尔值。",
        "The switch and status label share one boolean signal.",
        'switch(enabled, label: "Auto sync")\n    if enabled { text.note("Sync is on") } else { text.note("Paused") }',{enabled:true}],
    ["输入与选择", "slider", "滑块", "Slider",
        "使用指针或方向键调节数值。试试改变步长。",
        "Adjust values with pointer drag or arrow keys. Try changing the step size.",
        'text("Volume {volume}")\n    slider(volume, min: 0, max: 100, step: 1, width: 232)',{volume:65}],
    ["输入与选择", "select", "下拉选择", "Select",
        "展开列表并切换统计周期。",
        "Open the popup list to switch the active reporting period.",
        'select(period, '+choice+', width: 174)\n    text.note("View: {period}")',{period:"Week"}],
    ["输入与选择", "segmented", "分段选择", "Segmented",
        "同一组里的选项互斥。",
        "Mutually exclusive choices arranged in one compact segmented bar.",
        'segmented(period, '+choice+')\n    text.note("View: {period}")',{period:"Month"}],
    ["输入与选择", "radio_group", "单选组", "Radio Group",
        "用方向键移动选中项。",
        "Click or use arrow keys to move the active selection.",
        'radio_group(period, '+choice+')',{period:"Day"}],
    ["输入与选择", "color_picker", "颜色选择", "Color Picker",
        "打开面板调整颜色，观察色块更新。",
        "Open the color popover to adjust the swatch live.",
        'rect(width: 164, height: 48, background: ink, radius: 10)\n    color_picker(ink)',{ink:{color:"#2563eb"}}],
    ["输入与选择", "date_picker", "日期选择", "Date Picker",
        "在日期面板中切换月份或选定日期。",
        "Browse months and pick a date inside the calendar popover.",
        'date_picker(day)',{day:{date:"2026-12-22"}}],
    ["输入与选择", "time_picker", "时间选择", "Time Picker",
        "在输入框中选择时间。",
        "Pick hours and minutes from the interactive time popover.",
        'time_picker(at)',{at:{time:"09:30"}}],
    ["输入与选择", "calendar", "日历", "Calendar",
        "日历的选中日期绑定到同一份数据。",
        "Inline calendar view bound to the same reactive date value.",
        'calendar(day)',{day:{date:"2026-12-22"}}],
    ["布局与排版", "text", "文本", "Text",
        "标题与正文分别读取样式表中的排版规则。",
        "Headline and body text read typographic rules from the stylesheet.",
        'text.headline("{title}")\n    text.note("A quick tour of Aureole")',{title:"Field notes"},".headline { font_size: 30px; font_weight: bold; }"],
    ["布局与排版", "row", "水平布局", "Row Layout",
        "同一行内组合不同尺寸的元素。更改 gap 查看间距。",
        "Arrange elements of varying heights in one horizontal track. Try changing gap.",
        'row.track { rect.tile() rect.tile.high() rect.tile() }',{},
        ".track { gap: 12px; align: center; }\n.tile { width: 58px; height: 58px; radius: 10px; background: #a1a1aa; }\n.high { height: 90px; background: #2563eb; }"],
    ["布局与排版", "column", "垂直布局", "Column Layout",
        "一组宽度不同的元素共享同一个起点。",
        "Stack elements of different widths along one shared vertical axis.",
        'column(gap: 10) { rect.bar(width: 148) rect.bar(width: 230) rect.bar(width: 178) }',{},
        ".bar { height: 18px; radius: 6px; background: #52525b; }"],
    ["布局与排版", "rect", "色块", "Surface Rect",
        "悬停在色块上，观察背景色的过渡。",
        "Hover over the surface to observe the background color transition.",
        'rect.shape()',{},
        ".shape { width: 126px; height: 82px; radius: 18px; background: #2563eb; transition: background 200ms ease_out; &:hover { background: #0d9488; } }"],
    ["进阶示例", "data_grid", "万行可编辑表格", "10k-Row Data Grid",
        "内置虚拟数据网格：10,000 行流畅滚动、冻结首行与首列、拖动表头重排、Shift 选区与双击原地校验编辑。",
        "Built-in virtual data grid: smooth 10,000-row scrolling, frozen header & first column, draggable headers, Shift selection, and inline validated editing.",
        `row.spread {
        column(gap: 2) {
            text.grid_title("Virtual Data Grid")
            text.note("Frozen SKU · drag headers · double-click to edit")
        }
        row.badge_accent { text.badge_text("10,000 rows") }
    }
    slot(grid)`,
        {grid:{table:10000}},
        `.preview { align: stretch; justify: start; padding: 16px; gap: 12px; }
.spread { justify: space_between; align: center; }
.grid_title { font_size: 16px; font_weight: bold; color: $text; }
.badge_accent { background: $accent_soft; radius: 999px; padding: 4px 10px; }
.badge_text { font_size: 12px; font_weight: bold; color: $accent_text; }`],
    ["进阶示例", "settings_panel", "桌面偏好设置", "Desktop Settings",
        "声明式 .aur + .aurs 组合真实桌面卡片：自适应深浅色令牌、分段切换、开关条件分支与取色器联动。",
        "Declarative .aur + .aurs card with adaptive light/dark tokens, segmented control, conditional switch branch, and color picker.",
        `column.card {
        row.spread {
            column(gap: 2) {
                text.card_title("Workspace Sync")
                text.card_sub("Shared reactive signals")
            }
            if sync {
                row.pill_ok { text.ok_text("Live") }
            } else {
                row.pill_off { text.muted_text("Paused") }
            }
        }
        rect.sep()
        row.spread {
            text.field_label("Cadence")
            segmented(period, ${choice})
        }
        row.spread {
            column(gap: 2) {
                text.field_label("Background sync")
                if sync {
                    text.card_sub("Active · every {period}")
                } else {
                    text.card_sub("Paused · manual refresh")
                }
            }
            switch(sync)
        }
        rect.sep()
        row.swatch_bar {
            row(gap: 10, align: center) {
                rect(width: 28, height: 28, background: ink, radius: 7)
                column(gap: 1) {
                    text.field_label("Accent swatch")
                    text.card_sub("Live color token")
                }
            }
            color_picker(ink)
        }
    }`,
        {period:"Week", sync:true, ink:{color:"#2563eb"}},
        `${cardStyles}
.pill_ok { background: $success_soft; radius: 999px; padding: 3px 10px; }
.ok_text { font_size: 11.5px; font_weight: bold; color: $success; }
.pill_off { background: $fill; radius: 999px; padding: 3px 10px; }
.muted_text { font_size: 11.5px; font_weight: bold; color: $muted; }
.swatch_bar {
    background: $background;
    border: 1px $line;
    radius: 10px;
    padding: 10px 12px;
    justify: space_between;
    align: center;
}`],
    ["进阶示例", "release_dialog", "发布配置表单", "Release Form",
        "单行输入、步进数字框、复选框与禁用状态实时联动，修改项目名即同步更新按钮文案。",
        "Text field, stepper number field, checkbox, and disabled submit state synchronized in real time.",
        `column.card {
        row.spread {
            column(gap: 2) {
                text.card_title("New Release")
                text.card_sub("Native focus & validation")
            }
            row.badge_accent { text.badge_text("Run #{launched}") }
        }
        rect.sep()
        column(gap: 6) {
            text.field_label("Project name")
            text_field(name, width: 336, placeholder: "Project name")
        }
        row.spread {
            column(gap: 2) {
                text.field_label("Build workers")
                text.card_sub("Parallel jobs (1 - 40)")
            }
            number_field(seats, min: 1, max: 40, step: 1, width: 132)
        }
        checkbox(ready, label: "Verify signing & bundle assets")
        rect.sep()
        row.spread {
            if ready {
                text.ok_text("Checks passed")
            } else {
                text.card_sub("Confirm checklist")
            }
            button.primary("Launch {name}", disabled: !ready, on_click: submit)
        }
    }`,
        {name:"Aureole", seats:{number:8}, ready:true, launched:1, submit:{increment:"launched"}},
        `${cardStyles}
${primary}
.badge_accent { background: $accent_soft; radius: 999px; padding: 3px 10px; }
.badge_text { font_size: 11.5px; font_weight: bold; color: $accent_text; }
.ok_text { font_size: 12px; font_weight: bold; color: $success; }`],
];
export const catalog = specs.map(([group,id,label,labelEn,description,descriptionEn,body,values,style=""]) => ({
    group,groupEn:groupEnMap[group] || group,id,label,labelEn,description,descriptionEn,values,
    source:'use "./main.aurs"\n\ncolumn.preview {\n    '+body+'\n}',
    style:`.preview {
    grow: 1;
    justify: center;
    align: center;
    gap: 14px;
    padding: 12px;
}
.note { color: $muted; font_size: 13px; }
${style}`.trim()
}));
