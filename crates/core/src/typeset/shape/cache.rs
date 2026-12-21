//! 缓存 Harfrust 的整形计划与重复短文本。每个排版上下文独占工作缓冲。
use harfrust::{
    Buffer, Direction, Feature, Font, GlyphInfo, GlyphPosition, Script, ShapeOptions, ShapePlan,
    ShapePlanKey, ShaperFont,
};

struct Plan {
    font: Font,
    plan: ShapePlan,
}

#[derive(Default)]
struct Entry {
    plan: usize,
    size: u32,
    text: Vec<(char, u32)>,
    infos: Vec<GlyphInfo>,
    positions: Vec<GlyphPosition>,
}

#[derive(Default)]
pub(super) struct ShapeCache {
    plans: Vec<Plan>,
    buffer: Buffer,
    recent: Vec<Entry>,
    history: [u64; 32],
    replace: usize,
}

impl ShapeCache {
    pub(super) fn reset_fonts(&mut self) {
        self.plans.clear();
        self.clear_runs();
    }

    fn clear_runs(&mut self) {
        self.recent.clear();
        self.history.fill(0);
        self.replace = 0;
    }

    // Harfrust 的计划键描述脚本、方向和 OpenType 特性。调用方还要核对字面及轴坐标。
    fn plan(&mut self, font: &Font, script: Script, dir: Direction, features: &[Feature]) -> usize {
        let key = ShapePlanKey::new(font, Some(script), dir).features(features);
        if let Some(index) = self.plans.iter().rposition(|p| {
            std::ptr::eq(p.font.tables(), font.tables())
                && p.font.normalized_coords() == font.normalized_coords()
                && key.matches(&p.plan)
        }) {
            return index;
        }
        if self.plans.len() >= 64 {
            self.plans.drain(..32);
            // 下标已经改变，旧结果不再可用。
            self.clear_runs();
        }
        self.plans.push(Plan {
            font: font.clone(),
            plan: ShapePlan::new(font, dir, Some(script), None, features),
        });
        self.plans.len() - 1
    }

    pub(super) fn run(
        &mut self,
        font: &Font,
        script: Script,
        dir: Direction,
        size: f32,
        features: &[Feature],
        mut input: impl Iterator<Item = (char, u32)>,
    ) -> Option<(&[GlyphInfo], &[GlyphPosition])> {
        let plan = self.plan(font, script, dir, features);
        // 只探测短文本前缀。长文本余下的字符直接写入 Harfrust 的缓冲。
        const SHORT: usize = 16;
        let mut prefix = [('\0', 0); SHORT + 1];
        let mut len = 0;
        for pair in input.by_ref().take(SHORT + 1) {
            prefix[len] = pair;
            len += 1;
        }
        let prefix = &prefix[..len];
        let bits = size.to_bits();
        let mut save = false;
        if (1..=SHORT).contains(&len) {
            if let Some(i) = self
                .recent
                .iter()
                .position(|r| r.plan == plan && r.size == bits && r.text == prefix)
            {
                let entry = &self.recent[i];
                return Some((&entry.infos, &entry.positions));
            }
            // 二次出现才保存，避免滚动数字等一次性内容驱逐常用标签。
            let mut key = (u64::from(bits) << 16) ^ plan as u64;
            for &(c, cluster) in prefix {
                key = (key ^ ((c as u64) << 32 | u64::from(cluster)))
                    .wrapping_mul(0x9e3779b97f4a7c15);
                key ^= key >> 31;
            }
            let slot = &mut self.history[(key >> 59) as usize];
            let fingerprint = key | 1;
            save = *slot == fingerprint;
            *slot = fingerprint;
        }
        let buf = &mut self.buffer;
        buf.reset();
        buf.set_direction(dir);
        buf.set_script(Some(script));
        for (ch, cluster) in prefix.iter().copied().chain(input) {
            buf.push(ch as u32, cluster);
        }
        let options = ShapeOptions::new()
            .features(features)
            .plan(Some(&self.plans[plan].plan))
            .point_size(Some(size));
        harfrust::shape(&ShaperFont::new(font), buf, options).ok()?;
        let infos = buf.glyph_infos();
        let positions = buf.glyph_positions();
        if save && infos.len() <= 64 {
            let index = if self.recent.len() < 24 {
                self.recent.push(Entry::default());
                self.recent.len() - 1
            } else {
                let i = self.replace;
                self.replace = (i + 1) % self.recent.len();
                i
            };
            let entry = &mut self.recent[index];
            entry.plan = plan;
            entry.size = bits;
            entry.text.clear();
            entry.text.extend_from_slice(prefix);
            entry.infos.clear();
            entry.infos.extend_from_slice(infos);
            entry.positions.clear();
            entry.positions.extend_from_slice(positions);
        }
        Some((infos, positions))
    }
}
