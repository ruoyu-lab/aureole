// 主线程和 Worker 用同一个入口创建示例。
import { start, journal, journal_motion, journal_mixed } from "./browser.js";

export function startScene(scene, font, size) {
    if (scene === "mixed") return journal_mixed(font, ...size);
    if (scene === "fade" || scene === "repaint") {
        return journal_motion(font, ...size, scene === "repaint");
    }
    return (scene === "journal" ? journal : start)(font, ...size);
}
