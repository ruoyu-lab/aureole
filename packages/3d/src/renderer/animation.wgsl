// 每个线程求解一个独立姿态。拓扑顺序和蒙皮索引分离，矩阵在这一线程内顺序写回。
struct Params { time:f32, joints:u32, actors:u32, groups_x:u32 }
@group(0) @binding(0) var<storage,read> rig:array<vec4u>;
@group(0) @binding(1) var<storage,read> actors:array<vec4u>;
@group(0) @binding(2) var<storage,read_write> matrices:array<mat4x4f>;
@group(0) @binding(3) var<uniform> params:Params;

fn values(i:u32)->vec4f {return bitcast<vec4f>(rig[i]);}
fn unit(q:vec4f)->vec4f {
    if dot(q,q)<1e-16 {return vec4f(0,0,0,1);}
    return normalize(q);
}
fn slerp(a0:vec4f,b0:vec4f,t:f32)->vec4f {
    let a=unit(a0);
    let b=unit(b0);
    let c=dot(a,b);
    let end=select(b,-b,c<0.);
    if abs(c)>0.9995 {return unit(mix(a,end,t));}
    let angle=acos(clamp(abs(c),0.,1.));
    return unit(sin((1.-t)*angle)*a+sin(t*angle)*end);
}

fn sample_track(base:u32,time:f32,rest:vec4f,rotation:bool)->vec4f {
    if base==0u {return rest;}
    let track=rig[base];
    let cubic=track.y==2u;
    let stride=select(2u,4u,cubic);
    let first=base+1u;
    var lo=0u;
    var hi=track.x;
    while lo+1u<hi {
        let mid=(hi+lo)/2u;
        if values(first+mid*stride).x<=time {lo=mid;} else {hi=mid;}
    }
    let left=first+lo*stride;
    let item=left+select(1u,2u,cubic);
    let a=values(item);
    let start=values(left).x;
    if track.y==0u || hi==track.x || time<=start {return a;}
    let dt=max(1e-6,values(left+stride).x-start);
    let t=clamp((time-start)/dt,0.,1.);
    let b=values(item+stride);
    if cubic {
        let t2=t*t;
        let t3=t*t2;
        return (2.*t3-3.*t2+1.)*a+(t3-2.*t2+t)*dt*values(item+1u)
            +(-2.*t3+3.*t2)*b+(t3-t2)*dt*values(item+stride-1u);
    }
    if rotation {return slerp(a,b,t);}
    return mix(a,b,t);
}
fn local_time(state:vec4u,looping:u32)->f32 {
    let duration=bitcast<f32>(state.y);
    let time=params.time*bitcast<f32>(state.w)+bitcast<f32>(state.z);
    if looping!=0u && duration>0. {return time-floor(time/duration)*duration;}
    return clamp(time,0.,duration);
}
struct Pose { translation:vec4f, rotation:vec4f, scale:vec4f }
fn pose(rest:u32,channels:vec4u,time:f32)->Pose {
    return Pose(sample_track(channels.x,time,values(rest+1u),false),
        sample_track(channels.y,time,values(rest+2u),true),
        sample_track(channels.z,time,values(rest+3u),false));
}
fn matrix(p:Pose)->mat4x4f {
    let q=unit(p.rotation);
    let x=q.x; let y=q.y; let z=q.z; let w=q.w;
    return mat4x4f(
        vec4f(1.-2.*(y*y+z*z),2.*(x*y+z*w),2.*(x*z-y*w),0.)*p.scale.x,
        vec4f(2.*(x*y-z*w),1.-2.*(x*x+z*z),2.*(y*z+x*w),0.)*p.scale.y,
        vec4f(2.*(x*z+y*w),2.*(y*z-x*w),1.-2.*(x*x+y*y),0.)*p.scale.z,
        vec4f(p.translation.xyz,1.));
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid:vec3u) {
    let actor=gid.x+gid.y*params.groups_x*64u;
    if actor>=params.actors {return;}
    let base=actor*params.joints;
    let a=actors[actor*3u];
    let b=actors[actor*3u+1u];
    let blend=actors[actor*3u+2u];
    let w=bitcast<f32>(blend.z);
    let t=local_time(a,blend.x);
    let t2=local_time(b,blend.y);
    for (var i=0u;i<params.joints;i++) {
        let rest=4u+i*8u;
        let joint=rig[rest];
        var p=pose(rest,rig[a.x+joint.x],t);
        if w>0. {
            let q=pose(rest,rig[b.x+joint.x],t2);
            p=Pose(mix(p.translation,q.translation,w),slerp(p.rotation,q.rotation,w),mix(p.scale,q.scale,w));
        }
        var m=matrix(p);
        if joint.y!=0xffffffffu {m=matrices[base+joint.y]*m;}
        matrices[base+joint.x]=m;
    }
    for (var i=0u;i<params.joints;i++) {
        let rest=4u+i*8u;
        let k=base+rig[rest].x;
        let inv=mat4x4f(values(rest+4u),values(rest+5u),values(rest+6u),values(rest+7u));
        let space=mat4x4f(values(0u),values(1u),values(2u),values(3u));
        matrices[k]=space*matrices[k]*inv;
    }
}
