// The native host owns the sidecar files. Page URLs and user filenames are
// never used as filesystem paths. Only inert raster images are inlined.
(() => {
    "use strict";
    const maxBytes = 8 * 1024 * 1024;
    const raster = /^data:image\/(?:png|jpeg|webp|gif|avif|bmp);base64,[a-zA-Z0-9+/]+=*$/i;
    function read(blob) {
        if (blob.size > maxBytes) throw new RangeError();
        return new Promise((resolve, reject) => {
            const reader = new FileReader();
            reader.onload = () => resolve(reader.result);
            reader.onerror = reader.onabort = reject;
            reader.readAsDataURL(blob);
        });
    }
    async function image(src) {
        if (src.startsWith("blob:")) {
            const response = await fetch(src);
            if (!response.ok) throw new Error();
            src = await read(await response.blob());
        }
        if (src.length > 12 * 1024 * 1024 || !raster.test(src)) throw new TypeError();
        return src;
    }
    async function images(sources) {
        const result = [];
        let bytes = 0;
        for (const src of sources) {
            const data = await image(src);
            if ((bytes += data.length) > 12 * 1024 * 1024 - 2048) throw new RangeError();
            result.push(data);
        }
        return JSON.stringify(result);
    }
    async function files(list) {
        if (!list.length || list.length > 16 || list.some(f => f.webkitRelativePath) ||
            list.reduce((sum, f) => sum + f.size, 0) > maxBytes) throw new RangeError();
        return JSON.stringify(await Promise.all(list.map(async f => ({
            name: f.name, type: f.type, lastModified: f.lastModified,
            bytes: (await read(f)).split(",")[1],
        }))));
    }
    function reattach(el, payload) {
        const files = JSON.parse(payload);
        if (!Array.isArray(files) || !files.length || files.length > (el.multiple ? 16 : 1)
            || el.files.length || el.webkitdirectory) return;
        const transfer = new DataTransfer();
        for (const f of files) {
            if (typeof f.name !== "string" || /[\\/\0]/.test(f.name) ||
                typeof f.bytes !== "string" || typeof f.type !== "string") return;
            const bytes = Uint8Array.fromBase64(f.bytes);
            transfer.items.add(new File([bytes], f.name, {type:f.type, lastModified:f.lastModified}));
        }
        // Do not dispatch change or submit. A site may upload on change.
        el.files = transfer.files;
    }
    return {images, files, reattach, valid: src => typeof src === "string" && raster.test(src)};
})()
