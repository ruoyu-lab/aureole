export function spawnWorker() {
    return new Worker(new URL("./worker.js", import.meta.url), { type: "module", name: "Aureole" });
}

export function spawnBand() {
    return new Worker(new URL("./band-worker.js", import.meta.url), {type:"module", name:"Aureole raster"});
}
