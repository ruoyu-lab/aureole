// 帧格式与 src/gpu.rs 对应。绘制直接进入画布，不下载像素。
import { quadSource } from "./shader.js";

const STRIDE = 112;
const formats = [
    "float32x4",
    "float32x4",
    "float32x4",
    "float32x4",
    "unorm8x4",
    "unorm8x4",
    "unorm8x4",
    "float32",
    "float32x4",
    "uint32",
    "uint32",
    "uint32",
    "uint32",
];
const offsets = [0, 16, 32, 48, 64, 68, 72, 76, 80, 96, 100, 104, 108];

export async function createGPU() {
    if (!navigator.gpu) throw Error("WebGPU unavailable");
    const adapter = await navigator.gpu.requestAdapter();
    if (!adapter || adapter.info?.isFallbackAdapter || adapter.isFallbackAdapter)
        throw Error("No hardware adapter");
    const device = await adapter.requestDevice();
    try {
        const format = navigator.gpu.getPreferredCanvasFormat();
        const srgb = format + "-srgb";
        const module = device.createShaderModule({ label: "Aureole", code: quadSource });
        const blend = { srcFactor: "one", dstFactor: "one-minus-src-alpha", operation: "add" };
        const pipeline = await device.createRenderPipelineAsync({
            label: "Aureole quads",
            layout: "auto",
            vertex: {
                module,
                entryPoint: "vs_main",
                buffers: [
                    {
                        arrayStride: STRIDE,
                        stepMode: "instance",
                        attributes: formats.map((format, shaderLocation) => ({
                            format,
                            shaderLocation,
                            offset: offsets[shaderLocation],
                        })),
                    },
                ],
            },
            fragment: {
                module,
                entryPoint: "fs_main",
                constants: { RICH_SHAPES: true, PROJECTIVE_CLIPS: true, SPRITES: true },
                targets: [{ format: srgb, blend: { color: blend, alpha: blend } }],
            },
            primitive: { topology: "triangle-strip" },
        });
        return new Presenter(device, pipeline, format, srgb);
    } catch (error) {
        device.destroy();
        throw error;
    }
}

// 每个分组对应一个离屏通道。先构造有序批次，再按逆序绘制，父层只采样已完成的子层。
function plan(count, images, groups) {
    const passes = [{ end: count, clip: 0, draws: [] }];
    const stack = [0];
    let i = 0,
        g = 0,
        image = 0;
    while (i < count || g < groups.length || stack.length > 1) {
        const pass = passes[stack.at(-1)];
        if (g < groups.length && groups[g] === i && groups[g + 1] <= pass.end) {
            const id = passes.length;
            passes.push({ end: groups[g + 1], clip: groups[g + 2], draws: [] });
            pass.draws.push([count + id - 1, 1, id, 0]);
            stack.push(id);
            g += 3;
        } else if (i === pass.end && stack.length > 1) {
            stack.pop();
        } else if (image < images.length && images[image] === i) {
            pass.draws.push([i++, 1, 0, images[image + 1]]);
            image += 2;
        } else {
            const end = Math.min(pass.end, groups[g] ?? count, images[image] ?? count);
            if (end <= i) throw Error("Invalid WebGPU draw range");
            pass.draws.push([i, end - i, 0, 0]);
            i = end;
        }
    }
    return passes;
}

class Presenter {
    constructor(device, pipeline, format, srgb) {
        Object.assign(this, { device, pipeline, format, srgb });
        this.buffers = new Map();
        this.textures = new Map();
        this.images = new Map();
        this.bindings = new Map();
        this.targets = [];
        this.sampler = device.createSampler({ minFilter: "linear", magFilter: "linear" });
        for (let id = 0; id <= 4; id++) this.texture(id, 1, 1);
        this.empty = this.bind(1, [this.textures.get(4).view]);
        this.allocate("zero", 16, GPUBufferUsage.UNIFORM | GPUBufferUsage.STORAGE);
    }
    attach(canvas) {
        this.context = canvas.getContext("webgpu");
        if (!this.context) throw Error("Cannot create WebGPU canvas");
        this.context.configure({
            device: this.device,
            format: this.format,
            viewFormats: [this.srgb],
            alphaMode: "opaque",
        });
    }
    destroy() {
        this.context?.unconfigure();
        this.device.destroy();
    }
    bind(index, resources) {
        return this.device.createBindGroup({
            layout: this.pipeline.getBindGroupLayout(index),
            entries: resources.map((resource, binding) => ({ resource, binding })),
        });
    }
    allocate(key, size, usage) {
        let buffer = this.buffers.get(key);
        if (!buffer || buffer.size < size) {
            if (size > this.device.limits.maxBufferSize) throw Error("WebGPU buffer too large");
            buffer?.destroy();
            buffer = this.device.createBuffer({
                label: key,
                size: Math.max(64, 2 ** Math.ceil(Math.log2(size || 1))),
                usage: usage | GPUBufferUsage.COPY_DST,
            });
            this.buffers.set(key, buffer);
            this.bindings.clear();
        }
        return buffer;
    }
    texture(id, w, h) {
        if (Math.max(w, h) > this.device.limits.maxTextureDimension2D)
            throw Error("WebGPU texture too large");
        const format = id === 0 || id === 2 ? "r8unorm" : "rgba8unorm-srgb";
        const texture = this.device.createTexture({
            size: [w, h],
            format,
            usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
        });
        this.textures.get(id)?.texture.destroy();
        this.textures.set(id, { texture, view: texture.createView() });
        this.images.clear();
        this.bindings.clear();
    }
    image(id) {
        if (!this.images.has(id)) {
            const tex = this.textures.get(id || 4);
            if (!tex) throw Error("Missing WebGPU image");
            this.images.set(
                id,
                this.bind(2, [
                    this.textures.get(3).view,
                    tex.view,
                    this.sampler,
                    { buffer: this.buffers.get("zero") },
                ]),
            );
        }
        return this.images.get(id);
    }
    uniforms(index, width, height, scale, time, clip) {
        const buffer = this.allocate("globals" + index, 48, GPUBufferUsage.UNIFORM);
        const data = new Float32Array([width, height, 0, 0, scale, time, 1, 1, 0, 0, 0, 0]);
        new Uint32Array(data.buffer)[9] = clip;
        this.device.queue.writeBuffer(buffer, 0, data);
        if (!this.bindings.has(index)) {
            const storage = (key) => ({ buffer: this.buffers.get(key) });
            const page = (id) => this.textures.get(id).view;
            this.bindings.set(
                index,
                this.bind(0, [
                    { buffer },
                    page(0),
                    page(1),
                    this.sampler,
                    storage("layers"),
                    storage("clips"),
                    page(2),
                    storage("gradients"),
                    storage("zero"),
                ]),
            );
        }
        return this.bindings.get(index);
    }
    upload(bytes) {
        const u = new Uint32Array(bytes.buffer, bytes.byteOffset, bytes.byteLength / 4);
        // 头部的 8 个整数记录段长，其后的浮点数是缩放、时间和线性预乘底色。
        const [version, changed, count, layers, clips, gradients, images, groups] = u;
        if (version !== 1) throw Error("WebGPU packet version mismatch");
        const floats = new Float32Array(bytes.buffer, bytes.byteOffset, 16);
        this.scale = floats[8];
        this.time = floats[9];
        this.clear = Array.from(floats.subarray(10, 14));
        let offset = 64;
        const write = (key, size, pad = 0) => {
            const usage = key === "quads" ? GPUBufferUsage.VERTEX : GPUBufferUsage.STORAGE;
            const buffer = this.allocate(key, size + pad, usage);
            if (size)
                this.device.queue.writeBuffer(buffer, pad, bytes.buffer, bytes.byteOffset + offset, size);
            offset += size;
        };
        write("layers", (layers + groups) * 48);
        if (changed) {
            write("quads", (count + groups) * STRIDE);
            write("clips", clips * 64, 64); // 第 0 个裁剪保留为空
            write("gradients", gradients * 16);
            const start = offset / 4,
                split = start + images * 2;
            this.passes = plan(count, u.subarray(start, split), u.subarray(split, split + groups * 3));
            offset += images * 8 + groups * 12;
        }
        while (offset < bytes.length) {
            const k = offset / 4;
            const [id, op, x, y, w, h, length] = u.subarray(k, k + 7);
            offset += 28;
            if (op === 0) this.texture(id, w, h);
            else if (op === 1) {
                const texture = this.textures.get(id).texture;
                this.device.queue.writeTexture(
                    { texture, origin: [x, y] },
                    bytes.subarray(offset, offset + length),
                    { bytesPerRow: w * (id === 0 || id === 2 ? 1 : 4) },
                    [w, h],
                );
            } else if (op === 2) {
                this.textures.get(id)?.texture.destroy();
                this.textures.delete(id);
                this.images.delete(id);
            } else throw Error("Unknown WebGPU texture operation");
            offset += Math.ceil(length / 4) * 4;
        }
    }
    draw(bytes) {
        this.upload(bytes);
        const canvas = this.context.canvas;
        if (Math.max(canvas.width, canvas.height) > this.device.limits.maxTextureDimension2D)
            throw Error("Canvas exceeds WebGPU device limit");
        const output = this.context.getCurrentTexture();
        const { width, height } = output;
        if ((this.passes.length - 1) * width * height > 32 * 1024 * 1024)
            throw Error("WebGPU group budget exceeded");
        while (this.targets.length > this.passes.length - 1) this.targets.pop().texture.destroy();
        const encoder = this.device.createCommandEncoder();
        for (let i = this.passes.length - 1; i >= 0; i--) {
            const { draws, clip } = this.passes[i];
            let view;
            if (i === 0) {
                view = output.createView({ format: this.srgb });
            } else {
                let target = this.targets[i - 1];
                if (!target || target.texture.width !== width || target.texture.height !== height) {
                    target?.texture.destroy();
                    const texture = this.device.createTexture({
                        size: [width, height],
                        format: this.srgb,
                        usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING,
                    });
                    const surface = texture.createView();
                    target = this.targets[i - 1] = { texture, view: surface, bind: this.bind(1, [surface]) };
                }
                view = target.view;
            }
            const pass = encoder.beginRenderPass({
                colorAttachments: [
                    {
                        view,
                        loadOp: "clear",
                        storeOp: "store",
                        clearValue: i === 0 ? this.clear : [0, 0, 0, 0],
                    },
                ],
            });
            pass.setPipeline(this.pipeline);
            pass.setVertexBuffer(0, this.buffers.get("quads"));
            pass.setBindGroup(0, this.uniforms(i, width, height, this.scale, this.time, clip));
            for (const [start, n, group, image] of draws) {
                pass.setBindGroup(1, group ? this.targets[group - 1].bind : this.empty);
                pass.setBindGroup(2, this.image(image));
                pass.draw(4, n, 0, start);
            }
            pass.end();
        }
        this.device.queue.submit([encoder.finish()]);
    }
}
