// 每个内部节点最多提出一次成对细化请求。父子依赖和跨绘制的驻留预算由主机统一处理。
struct Page {
    center: vec3f,
    error: f32,
    extent: vec3f,
    id: u32,
}
struct View {
    planes: array<vec4f, 6>,
    eye: vec4f,
    forward: vec4f,
    world: mat4x4f,
    // 误差阈值、缩放、组投影系数（单物体为负）、是否剔除
    settings: vec4f,
}
@group(0) @binding(0) var<storage, read> directory: array<Page>;
@group(0) @binding(1) var<uniform> view: View;
@group(0) @binding(2) var<storage, read_write> output: array<atomic<u32>>;

@compute @workgroup_size(64)
fn request_pages(@builtin(global_invocation_id) gid: vec3u) {
    if gid.x >= arrayLength(&directory) { return; }
    let page = directory[gid.x];
    var projected = view.settings.z;
    if projected < 0. {
        let m = view.world;
        let c = (m * vec4f(page.center, 1.)).xyz;
        let r = abs(m[0].xyz) * page.extent.x + abs(m[1].xyz) * page.extent.y + abs(m[2].xyz) * page.extent.z;
        if view.settings.w != 0. {
            for (var i = 0u; i < 6u; i++) {
                let plane = view.planes[i];
                let radius = dot(abs(plane.xyz), r);
                let eps = 1e-5 + (dot(abs(c), abs(plane.xyz)) + radius + abs(plane.w)) * 1e-6;
                if dot(c, plane.xyz) + plane.w + radius < -eps { return; }
            }
        }
        projected = view.forward.w * view.settings.y;
        if view.eye.w > 0. {
            let nearest = dot(c - view.eye.xyz, view.forward.xyz) - dot(r, abs(view.forward.xyz));
            projected /= max(view.eye.w, nearest);
        }
    }
    let pixels = projected * page.error;
    if view.settings.x > 0. && pixels <= view.settings.x { return; }
    // 稳定页号直接寻址，没有全局追加计数器或任意截断的前缀。
    atomicOr(&output[page.id >> 5u], 1u << (page.id & 31u));
}
