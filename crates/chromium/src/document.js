// A private closure per frame context. The host passes data as V8
// arguments and binds a new sequence on each committed navigation.
((publish, editors, media) => {
    "use strict";
    let stop, receive, serial = 0;
    const encoder = new TextEncoder();
    const size = text => encoder.encode(text).length;
    const allowed = new Set(["text", "textarea", "email", "url", "search", "tel",
        "number", "date", "time", "datetime-local", "month", "week", "range",
        "color", "checkbox", "radio", "select-one", "select-multiple"]);
    const sensitive = /password|passwd|passphrase|one.?time|\botp|\bpin\b|cvv|cvc|cc[-_ ]|ccnumber|credit.?card|card.?(number|holder|expiry|code)|payment|security.?code|verification.?code|secret|token|\bssn\b|iban|webauthn/i;

    // Prefer a stable ID. For anonymous descendants, record the exact path
    // from a named ancestor. Never evaluate a selector from the session file.
    function locator(el) {
        const path = [];
        while (el && !el.id) {
            const parent = el.parentElement;
            if (!parent || path.length >= 20) return null;
            path.unshift([el.localName, Array.prototype.indexOf.call(parent.children, el)]);
            el = parent;
            if (el === document.documentElement) break;
        }
        return el ? [el.id, path] : null;
    }
    function find(loc) {
        let el = loc[0] ? document.getElementById(loc[0]) : document.documentElement;
        for (const [name, i] of loc[1]) {
            el = el?.children[i];
            if (!el || el.localName !== name) return null;
        }
        return el;
    }
    function editingHost(el) {
        if (!(el instanceof HTMLElement)) return null;
        if (document.designMode === "on") return document.body;
        if (!el.isContentEditable) return null;
        while (el.parentElement?.isContentEditable) el = el.parentElement;
        return el;
    }
    const standard = el => el instanceof HTMLInputElement ||
        el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement;
    const kind = el => standard(el) ? (el.type === "file" ? "attachment" : el.type) : "richtext";
    const formOf = el => standard(el) ? el.form : el?.closest("form");

    // Rich drafts are small trees of text and inert formatting. Never parse
    // session data as HTML or copy arbitrary attributes, URLs or CSS.
    const tags = new Set(["p", "div", "br", "span", "b", "strong", "i", "em", "u",
        "s", "strike", "del", "sub", "sup", "pre", "code", "mark", "blockquote",
        "ul", "ol", "li", "h1", "h2", "h3", "h4", "h5", "h6", "hr", "a"]);
    function link(href) {
        if (!href || !URL.canParse(href)) return "";
        const u = new URL(href);
        return (u.protocol === "https:" || u.protocol === "http:") &&
            !u.username && !u.password ? u.href : "";
    }
    // A change detector for prefilled editors, not a security check. Keep
    // only a short fingerprint of the original text before the first edit.
    function textStamp(el) {
        const text = el.textContent;
        let hash = 2166136261;
        for (let i = 0; i < text.length; i++)
            hash = Math.imul(hash ^ text.charCodeAt(i), 16777619);
        return [text.length, hash].join("/");
    }
    function richValue(el, base, sources, captureModel = false) {
        let count = 0, length = 0;
        function read(node, depth) {
            if (++count > 2048 || depth > 32) throw new RangeError();
            if (node.nodeType === Node.TEXT_NODE) {
                length += node.data.length;
                if (length > 32768) throw new RangeError();
                return node.data;
            }
            if (node instanceof HTMLImageElement && !node.hidden) {
                const src = node.currentSrc || (node.getAttribute("src") ? node.src : "");
                let ref = link(src);
                if (!ref && (src.startsWith("blob:") || src.startsWith("data:image/")) && sources.length < 32) {
                    ref = sources.indexOf(src);
                    if (ref < 0) ref = sources.push(src) - 1;
                }
                if (ref === "") return "";
                return ["img", ref, node.alt.slice(0, 512), node.width, node.height];
            }
            if (!(node instanceof HTMLElement) || node.hidden ||
                node.matches("script,style,template,noscript,iframe,object,embed,img,video,audio,[contenteditable=false]")) return "";
            const tag = tags.has(node.localName) ? node.localName : "span";
            const style = node.style;
            const flags = Number(style.fontWeight === "bold" || Number(style.fontWeight) >= 600)
                | (style.fontStyle === "italic" ? 2 : 0)
                | (style.textDecorationLine.includes("underline") ? 4 : 0)
                | (style.textDecorationLine.includes("line-through") ? 8 : 0);
            return [tag, Array.from(node.childNodes, n => read(n, depth + 1)), flags,
                tag === "a" ? link(node.href) : "",
                ...(tag === "a" && node.hasAttribute("download") ? [node.download.slice(0, 255)] : [])];
        }
        try {
            const tree = {base, nodes: Array.from(el.childNodes, n => read(n, 0))};
            const model = captureModel && editors.capture(el, sources);
            if (model) {
                const combined = JSON.stringify({...tree, model});
                if (size(combined) <= 32768) return combined;
            }
            return JSON.stringify(tree);
        } catch { return null; }
    }
    function restoreRich(el, value, originals, images) {
        let count = 0;
        function build(node, depth) {
            if (++count > 2048 || depth > 32) throw new RangeError();
            if (typeof node === "string") return document.createTextNode(node);
            if (Array.isArray(node) && node[0] === "img") {
                const src = Number.isInteger(node[1]) ? images[node[1]] :
                    (typeof node[1] === "string" ? link(node[1]) : "");
                const alt = typeof node[2] === "string" ? node[2].slice(0, 512) : "";
                if (!src || (!media.valid(src) && !link(src))) return document.createTextNode(alt);
                const img = document.createElement("img");
                img.alt = alt;
                img.referrerPolicy = "no-referrer";
                if (node[3] > 0 && node[3] <= 8192) img.width = node[3];
                if (node[4] > 0 && node[4] <= 8192) img.height = node[4];
                img.src = src;
                return img;
            }
            if (!Array.isArray(node) || !tags.has(node[0]) || !Array.isArray(node[1]))
                throw new TypeError();
            const [tag, children, flags, href] = node;
            const item = document.createElement(tag);
            if (tag === "a" && typeof href === "string" && link(href)) {
                item.href = link(href);
                if (typeof node[4] === "string") item.download = node[4].slice(0, 255);
            }
            if (flags & 1) item.style.fontWeight = "bold";
            if (flags & 2) item.style.fontStyle = "italic";
            if (flags & 12) item.style.textDecorationLine =
                [flags & 4 ? "underline" : "", flags & 8 ? "line-through" : ""].join(" ").trim();
            for (const child of children) item.append(build(child, depth + 1));
            return item;
        }
        try {
            const {base, nodes, model} = JSON.parse(value);
            if (!Array.isArray(nodes)) return;
            if (!model && !images.length && richValue(el, base, []) === value) {
                originals.set(el, base);
                return;
            }
            if (el.textContent.trim() && textStamp(el) !== base) return;
            const fragment = document.createDocumentFragment();
            for (const node of nodes) fragment.append(build(node, 0));
            if (!editors.restore(el, model, images)) el.replaceChildren(fragment);
            originals.set(el, base);
        } catch { /* Leave the original editor intact on malformed drafts. */ }
    }

    function safe(el) {
        if (standard(el)) {
            if ((!allowed.has(el.type) && !(el.type === "file" && !el.webkitdirectory)) || el.matches(":disabled, :autofill") || el.readOnly) return false;
        } else if (!el || editingHost(el) !== el || el.closest('[aria-readonly=true], [aria-disabled=true], [data-private], [autocomplete=off]') ||
            el.querySelector('input, textarea, select, [autocomplete=off], [data-private]')) return false;
        const form = formOf(el);
        if (form && (form.autocomplete === "off" || form.querySelector('input[type="password"]') ||
            !URL.canParse(form.action, location.href) ||
            new URL(form.action, location.href).origin !== self.origin)) return false;
        const ac = el.getAttribute("autocomplete") || "";
        if (/\boff\b/i.test(ac)) return false;
        const hints = [ac, el.name, el.id, el.placeholder, el.getAttribute("aria-label"), el.getAttribute("data-placeholder"),
            el.labels?.[0]?.textContent, form?.id, form?.name].join(" ")
            .replace(/([a-z])([A-Z])/g, "$1 $2").replaceAll("_", " ");
        return !sensitive.test(hints);
    }
    function keyFor(el, field) {
        const loc = locator(el);
        if (!loc) return null;
        const form = field ? formOf(el) : null;
        const key = JSON.stringify([loc, el.localName, field ? el.name : "",
            form ? locator(form) : null, form ? new URL(form.action, location.href).pathname : ""]);
        return size(key) <= 1024 ? key : null;
    }
    function resolve(key, field) {
        try {
            const el = find(JSON.parse(key)[0]);
            return el && keyFor(el, field) === key ? el : null;
        } catch { return null; }
    }
    function valueOf(el) {
        if (el.type === "checkbox" || el.type === "radio") return String(el.checked);
        if (el.multiple && el instanceof HTMLSelectElement)
            return JSON.stringify(Array.from(el.selectedOptions, o => o.value));
        return el.value;
    }

    return (sequence, url, json, delivery) => {
        if (delivery) return receive?.(sequence, url, json);
        stop?.();
        if (location.href !== url || self.origin === "null") return;
        const saved = JSON.parse(json);
        const fields = new Map(saved.fields.map(f => [f.key, f]));
        const panes = new Map(saved.panes.map(p => [p.key, p]));
        const pendingFields = new Set(fields.keys());
        const editedRich = new Map();
        const originals = new WeakMap();
        const bundles = new Map(), jobs = new Map(), revisions = new Map();
        const cached = new WeakMap();
        const pendingPanes = new Set(panes.keys());
        const controller = new AbortController();
        const listen = (name, fn) => addEventListener(name, fn,
            {capture: true, passive: true, signal: controller.signal});
        let retry, timer, previous = json;
        const current = () => !controller.signal.aborted && location.href === url;
        stop = () => {
            controller.abort();
            jobs.clear();
            receive = undefined;
            clearTimeout(timer);
            clearTimeout(retry);
        };

        // Attachment data is delivered only after a Rune toolbar choice.
        // Large buffers travel once, independently of the text checkpoint.
        receive = (token, key, data) => {
            if (!current() || token !== sequence) return;
            const done = jobs.get(key);
            if (done) {
                jobs.delete(key);
                done(data);
                return;
            }
            const field = [...fields.values()].find(f => f.asset === key);
            if (!field) return;
            if (field.kind === "attachment" && !data) {
                fields.delete(field.key);
                pendingFields.delete(field.key);
                save();
                return;
            }
            bundles.set(key, data);
            pendingFields.add(field.key);
            if (document.readyState !== "loading") {
                clearTimeout(retry);
                attempts = 0;
                restore();
            }
        };
        function persist(prefix, promise, key, done) {
            const revision = revisions.get(key);
            promise.then(data => {
                if (!current() || revision !== revisions.get(key) || data.length > 12 * 1024 * 1024) return;
                const request = prefix + "-" + (++serial);
                jobs.set(request, asset => {
                    if (asset && current() && revision === revisions.get(key)) done(asset);
                });
                publish(sequence, request, data);
            }).catch(() => {}); // Preserve text if a blob expired or exceeded the budget.
        }
        function captureRich(el, key) {
            const sources = [];
            const value = richValue(el, originals.get(el), sources, true);
            const old = cached.get(el);
            const same = old && old.sources.length === sources.length &&
                sources.every((src, i) => src === old.sources[i]);
            storeField(key, "richtext", value, el, same ? old.asset : undefined);
            if (!fields.has(key) || !sources.length || same) return;
            const bundle = {sources};
            cached.set(el, bundle);
            persist("image", media.images(sources), key, asset => {
                const field = fields.get(key);
                if (!field || cached.get(el) !== bundle) return;
                bundle.asset = field.asset = asset;
                save();
            });
        }
        function captureFiles(el, key) {
            revisions.set(key, (revisions.get(key) || 0) + 1);
            fields.delete(key);
            save();
            const list = Array.from(el.files);
            if (!list.length) return;
            const label = list.length === 1 ? list[0].name : list.length + " files";
            persist("upload", media.files(list), key, asset => {
                if (!safe(el) || !el.isConnected || !list.every((f, i) => el.files[i] === f)) return;
                storeField(key, "attachment", label, el, asset);
                save();
            });
        }

        listen("beforeinput", event => {
            if (!event.isTrusted || !current() || standard(event.target)) return;
            const el = editingHost(event.target);
            if (!el || !safe(el)) return;
            if (!originals.has(el)) originals.set(el, textStamp(el));
            // Model-driven editors can consume beforeinput and update their
            // own tree without ever emitting a DOM input event.
            if (editors.supports(el)) edit(event);
        });

        function save() {
            clearTimeout(timer);
            timer = undefined;
            if (!current()) return;
            // Let the editor finish handling the input before walking its
            // tree. Multiple events in one turn share a single snapshot.
            for (const [key, el] of editedRich) {
                if (el.isConnected && safe(el) && keyFor(el, true) === key)
                    captureRich(el, key);
            }
            editedRich.clear();
            const data = {fields: [...fields.values()], panes: [...panes.values()]};
            // Drop the oldest entries from the live maps too, so later edits
            // cannot grow the working set or resurrect evicted fields.
            let text = JSON.stringify(data);
            let bytes = size(text);
            if (bytes > 48 * 1024) {
                while (bytes > 48 * 1024) {
                    const list = data.panes.length ? data.panes : data.fields;
                    const item = list.shift();
                    if (!item) return;
                    bytes -= size(JSON.stringify(item)) + Number(list.length > 0);
                    (list === data.panes ? panes : fields).delete(item.key);
                }
                text = JSON.stringify(data);
            }
            if (text !== previous) {
                previous = text;
                publish(sequence, text);
            }
        }
        function remember(map, key, value) {
            map.delete(key);
            map.set(key, value);
            if (map.size > 64) map.delete(map.keys().next().value);
        }
        function storeField(key, type, value, el, asset) {
            if (value === null || value.length > 32768 || size(value) > 32768 ||
                /^(?:\d[ -]?){13,19}$/.test((type === "richtext" ? el.textContent : value).trim()))
                fields.delete(key);
            else remember(fields, key, {key, kind: type, value, asset});
        }
        function edit(event) {
            if (!event.isTrusted || !current()) return;
            const el = standard(event.target) ? event.target : editingHost(event.target);
            if (!safe(el)) return;
            const key = keyFor(el, true);
            if (!key) return;
            pendingFields.delete(key);
            if (el.type === "file") {
                if (event.type === "change") captureFiles(el, key);
                return;
            }
            if (standard(el)) storeField(key, el.type, valueOf(el), el);
            else editedRich.set(key, el);
            // Coalesce input/change from one action and leave the input handler
            // before serializing anything.
            clearTimeout(timer);
            timer = setTimeout(save, 0);
        }
        // Editors may consume a trusted paste or drop and insert their own
        // image nodes without dispatching input.
        for (const name of ["paste", "drop"]) listen(name, event => {
            if (!event.isTrusted || standard(event.target)) return;
            const el = editingHost(event.target);
            if (!el || !safe(el)) return;
            if (!originals.has(el)) originals.set(el, textStamp(el));
            edit(event);
        });
        listen("input", edit);
        listen("change", edit);
        function clearForm(e) {
            // Let the page finish dispatching before checking preventDefault.
            setTimeout(() => {
                if (e.defaultPrevented || !current()) return;
                for (const key of [...fields.keys(), ...editedRich.keys(), ...revisions.keys()]) {
                    const el = resolve(key, true);
                    if (formOf(el) === e.target) {
                        revisions.set(key, (revisions.get(key) || 0) + 1);
                        cached.delete(el);
                        originals.delete(el);
                        editedRich.delete(key);
                        fields.delete(key);
                        pendingFields.delete(key);
                    }
                }
                save();
            });
        }
        listen("reset", clearForm);
        listen("submit", clearForm);
        listen("scroll", e => {
            const root = e.target === document || e.target === document.scrollingElement;
            if (!current() || (root && self === top)) return;
            const el = root ? document.scrollingElement : e.target;
            if (!(el instanceof Element)) return;
            const key = root ? "root" : keyFor(el, false);
            if (!key || pendingPanes.has(key)) return;
            const x = Math.round(el.scrollLeft), y = Math.round(el.scrollTop);
            if (!x && !y) panes.delete(key);
            else remember(panes, key, {key, x, y});
            if (timer === undefined) timer = setTimeout(save, 60);
        });
        listen("pagehide", save);
        listen("visibilitychange", () => { if (document.hidden) save(); });

        // Retry only unresolved elements while an application mounts its UI.
        // Do not take the scroll position back from a user who has moved on.
        for (const name of ["wheel", "touchstart", "pointerdown", "keydown"])
            listen(name, () => pendingPanes.clear());
        let attempts = 0;
        function restore() {
            if (!current()) return;
            for (const key of pendingFields) {
                const field = fields.get(key);
                const el = resolve(key, true);
                if (!el || !field) continue;
                if (field.kind === "richtext" && !editingHost(el)) continue;
                if (!safe(el) || kind(el) !== field.kind) {
                    pendingFields.delete(key);
                    fields.delete(key);
                    continue;
                }
                if (field.asset && !bundles.has(field.asset)) continue;
                if (field.kind === "richtext") {
                    let images = [];
                    if (field.asset) {
                        try { images = JSON.parse(bundles.get(field.asset)); } catch {}
                        if (!Array.isArray(images) || !images.every(media.valid)) images = [];
                        cached.set(el, {sources: images, asset: field.asset});
                    }
                    restoreRich(el, field.value, originals, images);
                } else if (field.kind === "attachment") {
                    try { media.reattach(el, bundles.get(field.asset)); } catch {}
                } else if (el.type === "checkbox" || el.type === "radio") el.checked = field.value === "true";
                else if (el instanceof HTMLSelectElement) {
                    let values;
                    try { values = el.multiple ? JSON.parse(field.value) : [field.value]; }
                    catch { continue; }
                    if (!Array.isArray(values) || !values.every(v => Array.from(el.options).some(o => o.value === v))) continue;
                    for (const option of el.options) option.selected = values.includes(option.value);
                } else if (el.value === el.defaultValue || !el.value) el.value = field.value;
                if (field.asset) bundles.delete(field.asset);
                pendingFields.delete(key);
            }
            for (const key of pendingPanes) {
                const root = key === "root" && self !== top;
                const el = root ? document.scrollingElement : resolve(key, false);
                const pane = panes.get(key);
                if (!el || !pane || (!root && el === document.scrollingElement)) continue;
                el.scrollTo({left: pane.x, top: pane.y, behavior: "instant"});
                if (Math.abs(el.scrollLeft - pane.x) < 1 && Math.abs(el.scrollTop - pane.y) < 1)
                    pendingPanes.delete(key);
            }
            if (++attempts < 8 && (pendingFields.size || pendingPanes.size))
                retry = setTimeout(restore, Math.min(40 * 2 ** attempts, 800));
            else pendingPanes.clear();
        }
        if (fields.size || panes.size) {
            if (document.readyState === "loading") listen("DOMContentLoaded", restore);
            else restore();
        }
    };
})
