// Only ask the editor attached to the edited DOM node for its document.
// Do not serialize the window, plugins, undo stacks or arbitrary properties.
(() => {
    "use strict";
    function adapter(el) {
        const custom = el.browserSession;
        if (typeof custom?.capture === "function" && typeof custom.restore === "function" &&
            typeof custom.version === "string" && custom.version.length <= 64) {
            return {id: "custom/" + custom.version,
                get: () => custom.capture(), set: value => custom.restore(value)};
        }
        const lexical = el.__lexicalEditor;
        if (lexical?.getEditorState && lexical.parseEditorState && lexical.setEditorState)
            return {id: "lexical", get: () => lexical.getEditorState().toJSON(),
                set: value => lexical.setEditorState(lexical.parseEditorState(JSON.stringify(value)))};
        if (el.classList.contains("ql-editor")) {
            const box = el.parentElement;
            const quill = box?.__quill || window.Quill?.find?.(box);
            if (quill?.getContents && quill.setContents)
                return {id: "quill", get: () => ({ops: quill.getContents().ops,
                    selection: quill.getSelection?.() ?? null}),
                    set: value => {
                        quill.setContents(value.ops, "silent");
                        if (value.selection && document.activeElement === el)
                            quill.setSelection?.(value.selection.index, value.selection.length, "silent");
                    }};
        }
        const tiptap = el.editor;
        const view = tiptap?.view;
        if (view?.dom === el && view.state?.schema && view.updateState)
            return {id: "prosemirror", get: () => ({doc: view.state.doc.toJSON(),
                selection: view.state.selection.toJSON()}), set: value => {
                const state = view.state;
                const doc = state.schema.nodeFromJSON(value.doc);
                doc.check();
                const tr = state.tr.replaceWith(0, state.doc.content.size, doc.content);
                tr.setSelection(state.selection.constructor.fromJSON(tr.doc, value.selection));
                view.updateState(state.apply(tr.setMeta("addToHistory", false)));
            }};
        return null;
    }

    // Validate on both sides of storage. Rich embeds and HTML belong to
    // the browser's separate, filtered DOM fallback.
    function check(value, depth = 0) {
        if (depth > 32) return false;
        if (value == null || typeof value === "boolean" || typeof value === "number") return true;
        if (typeof value === "string")
            return !/^\s*(?:javascript|vbscript|data|blob|file):/i.test(value) &&
                !/<\/?[a-z][^>]*>/i.test(value);
        if (typeof value !== "object") return false;
        return Object.entries(value).every(([key, child]) =>
            !/^(?:__proto__|prototype|constructor|html|innerHTML|on\w+|password|token|secret|credentials|cookie|authorization)$/i.test(key) &&
            check(child, depth + 1));
    }
    return {
        supports(el) {
            try {return !!adapter(el);} catch {return false;}
        },
        capture(el, sources) {
            try {
                const a = adapter(el);
                if (!a) return;
                // Refer to the image bundle from the editor model too. A
                // large data URL must never wind up in the text checkpoint.
                const json = JSON.stringify(a.get(), (key, value) => {
                    if ((key === "image" || key === "src") && typeof value === "string"
                        && /^(?:data:image\/|blob:)/.test(value)) {
                        const index = sources.indexOf(value);
                        if (index < 0) throw new TypeError();
                        return {browserImage: index};
                    }
                    return value;
                });
                if (json.length > 24576) return;
                const data = JSON.parse(json);
                if (check(data)) return {id: a.id, data};
            } catch { /* Editor disposed or unsuitable for a snapshot. */ }
        },
        restore(el, model, images) {
            if (!model) return false;
            try {
                const a = adapter(el);
                if (!a || a.id !== model.id || !check(model.data)) return false;
                const data = JSON.parse(JSON.stringify(model.data), (key, value) => {
                    if ((key === "image" || key === "src") && Number.isInteger(value?.browserImage)) {
                        const src = images[value.browserImage];
                        if (!src) throw new TypeError();
                        return src;
                    }
                    return value;
                });
                return a.set(data) !== false;
            } catch { return false; }
        },
    };
})()
