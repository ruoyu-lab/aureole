// 主线程和 Worker 用同一个入口创建示例。
import { stock_grid, editing, start, journal, journal_motion, journal_mixed } from "./browser.js";

export function startScene(scene, font, size) {
    if (scene === "grid") return stock_grid(font, ...size);
    if (scene === "editing") return editing(font, ...size);
    if (scene === "mixed") return journal_mixed(font, ...size);
    if (scene === "fade" || scene === "repaint") {
        return journal_motion(font, ...size, scene === "repaint");
    }
    return (scene === "journal" ? journal : start)(font, ...size);
}
