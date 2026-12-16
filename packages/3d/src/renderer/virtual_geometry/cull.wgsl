struct Cluster {
    lo: vec4f,
    hi: vec4f,
    args: vec4u,
}
struct Input {
    planes: array<vec4f, 6>,
    clusters: array<Cluster>,
}
struct Draw {
    indices:u32, instances:u32, start:u32, base:i32, first:u32,
}
@group(0) @binding(0) var<storage,read> input:Input;
@group(0) @binding(1) var<storage,read_write> commands:array<Draw>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid:vec3u) {
    let k=gid.x;
    if k>=arrayLength(&input.clusters) {return;}
    let g=input.clusters[k];
    var count=g.args.y;
    for(var i=0u;i<6u;i++) {
        let p=input.planes[i];
        let v=select(g.lo.xyz,g.hi.xyz,p.xyz>=vec3f(0.));
        let eps=max(1e-5,(dot(abs(v),abs(p.xyz))+abs(p.w))*1e-6);
        if dot(v,p.xyz)+p.w < -eps {count=0u;break;}
    }
    commands[k]=Draw(g.args.x,count,g.args.z,0,g.args.w);
}
