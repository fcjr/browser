// Mirrors one origin's localStorage and IndexedDB. Both engines run this file,
// Chromium in a blank page on that origin and Firefox in a sandbox. The host
// supplies the storage objects and carries messages to Rune.
//
// Names, keys and values are JSON text throughout. That keeps lone surrogates
// and keys such as __proto__ intact on the way through Rust.
//
//   state = { local: {key: value}, databases: {name: database} }
//   database = { version, schema, records: {store: {key: value}} } | { skip }
//
// A delta has the same shape. null removes an entry, and a database without a
// schema holds only the records that changed.
function siteDataAgent({ indexedDB, local, send, delay }) {
  const LIMIT = 16 * 1024 * 1024;
  const BATCH = 256;
  const text = JSON.stringify;
  const tag = (value) => Object.prototype.toString.call(value).slice(8, -1);
  let base = { local: {}, databases: {} };
  let queue = Promise.resolve();

  const VIEWS = {
    Int8Array,
    Uint8Array,
    Uint8ClampedArray,
    Int16Array,
    Uint16Array,
    Int32Array,
    Uint32Array,
    Float32Array,
    Float64Array,
    BigInt64Array,
    BigUint64Array,
    DataView,
  };
  if (typeof Float16Array === "function") VIEWS.Float16Array = Float16Array;
  const ERRORS = {
    Error,
    EvalError,
    RangeError,
    ReferenceError,
    SyntaxError,
    TypeError,
    URIError,
  };

  // Structured clones become tagged JSON. Blob contents can only be read
  // asynchronously, after the transaction, so leave a slot for each of them.
  function encode(root, blobs) {
    const seen = new Map();
    const pairs = (entries) => entries.map(([k, v]) => [walk(k), walk(v)]);
    function walk(value) {
      switch (typeof value) {
        case "string":
        case "boolean":
          return value;
        case "undefined":
          return { u: 1 };
        case "bigint":
          return { i: String(value) };
        case "number":
          return Number.isFinite(value) && !Object.is(value, -0)
            ? value
            : { n: Object.is(value, -0) ? "-0" : String(value) };
      }
      if (value === null) return null;
      if (seen.has(value)) return { r: seen.get(value) };
      seen.set(value, seen.size);
      const kind = tag(value);
      switch (kind) {
        case "Array": {
          const keys = Object.keys(value);
          return keys.length === value.length &&
            keys.every((key, i) => key === String(i))
            ? { a: value.map(walk) }
            : { A: [value.length, keys.map((k) => [k, walk(value[k])])] };
        }
        case "Object":
          return { o: Object.keys(value).map((k) => [k, walk(value[k])]) };
        case "Date":
          return { d: text(value.getTime()) };
        case "Map":
          return { m: pairs([...value]) };
        case "Set":
          return { s: [...value].map(walk) };
        case "RegExp":
          return { x: [value.source, value.flags] };
        case "Boolean":
        case "Number":
        case "String":
        case "BigInt":
          return { p: walk(value.valueOf()) };
        case "ArrayBuffer":
          return { b: new Uint8Array(value).toBase64() };
        case "Error":
          return {
            e: [value.name, String(value.message), String(value.stack || "")],
          };
        case "Blob":
        case "File": {
          const slot = { f: [value.type, null] };
          if (kind === "File") slot.f.push(value.name, value.lastModified);
          blobs.push([value, slot]);
          return slot;
        }
      }
      if (VIEWS[kind])
        return {
          v: [
            kind,
            walk(value.buffer),
            value.byteOffset,
            kind === "DataView" ? value.byteLength : value.length,
          ],
        };
      // CryptoKey, file handles and image types don't survive a copy.
      throw new TypeError("Cannot copy " + kind);
    }
    return walk(root);
  }

  function decode(source) {
    const seen = [];
    // Register each object before its children, in the encoder's order.
    const keep = (value) => (seen.push(value), value);
    function walk(node) {
      if (node === null || typeof node !== "object") return node;
      const [[kind, data]] = Object.entries(node);
      switch (kind) {
        case "u":
          return undefined;
        case "i":
          return BigInt(data);
        case "n":
          return Number(data);
        case "r":
          return seen[data];
        case "a": {
          const list = keep([]);
          for (const item of data) list.push(walk(item));
          return list;
        }
        case "A": {
          const list = keep(new Array(data[0]));
          for (const [k, v] of data[1]) list[k] = walk(v);
          return list;
        }
        case "o": {
          const object = keep({});
          for (const [k, v] of data)
            Object.defineProperty(object, k, {
              value: walk(v),
              enumerable: true,
              configurable: true,
              writable: true,
            });
          return object;
        }
        case "d":
          return keep(new Date(JSON.parse(data) ?? NaN));
        case "m": {
          const map = keep(new Map());
          for (const [k, v] of data) map.set(walk(k), walk(v));
          return map;
        }
        case "s": {
          const set = keep(new Set());
          for (const v of data) set.add(walk(v));
          return set;
        }
        case "x":
          return keep(new RegExp(data[0], data[1]));
        case "p":
          return keep(Object(walk(data)));
        case "b":
          return keep(Uint8Array.fromBase64(data).buffer);
        case "e": {
          const [name, message, stack] = data;
          const error = keep(new (ERRORS[name] || Error)(message));
          for (const [k, v] of Object.entries({ name, stack }))
            Object.defineProperty(error, k, {
              value: v,
              configurable: true,
              writable: true,
            });
          return error;
        }
        case "f": {
          const [type, bytes, name, lastModified] = data;
          const parts = [Uint8Array.fromBase64(bytes)];
          return keep(
            name === undefined
              ? new Blob(parts, { type })
              : new File(parts, name, { type, lastModified }),
          );
        }
        case "v": {
          const slot = seen.push(null) - 1;
          const [name, buffer, offset, length] = data;
          return (seen[slot] = new VIEWS[name](walk(buffer), offset, length));
        }
      }
      throw new TypeError("Unknown value");
    }
    return walk(JSON.parse(source));
  }

  const done = (request) =>
    new Promise((resolve, reject) => {
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
  const finished = (transaction) =>
    new Promise((resolve, reject) => {
      transaction.oncomplete = () => resolve();
      transaction.onabort = () =>
        reject(transaction.error || new Error("Transaction aborted"));
    });

  // A page with an older connection can block an upgrade indefinitely. Give up
  // and let the next scan try again. A late grant must not write stale data.
  async function connect(name, version, upgrade) {
    const request =
      version === undefined
        ? indexedDB.open(name)
        : indexedDB.open(name, version);
    let abandoned = false;
    request.onupgradeneeded = () => {
      if (abandoned || !upgrade) request.transaction.abort();
      else
        try {
          upgrade(request.result, request.transaction);
        } catch (error) {
          request.transaction.abort();
          throw error;
        }
    };
    const opened = done(request).then((db) => {
      if (abandoned) db.close();
      // Never stand in the way of the page's own upgrade.
      db.onversionchange = () => db.close();
      return db;
    });
    opened.catch(() => {});
    return Promise.race([
      opened,
      delay(3000).then(() => {
        abandoned = true;
        throw new Error("Database is busy");
      }),
    ]);
  }

  async function readDatabase(name) {
    const db = await connect(name);
    try {
      const names = [...db.objectStoreNames].sort();
      const schema = {};
      const records = {};
      const blobs = [];
      const trees = [];
      let size = 0;
      if (names.length) {
        const transaction = db.transaction(names, "readonly");
        const ended = finished(transaction);
        ended.catch(() => {});
        for (const storeName of names) {
          const store = transaction.objectStore(storeName);
          schema[storeName] = {
            keyPath: store.keyPath,
            autoIncrement: store.autoIncrement,
            indexes: [...store.indexNames].sort().map((indexName) => {
              const index = store.index(indexName);
              return [
                indexName,
                index.keyPath,
                index.unique,
                index.multiEntry,
              ];
            }),
          };
          const rows = (records[text(storeName)] = {});
          let range = null;
          for (;;) {
            const [keys, values] = await Promise.all([
              done(store.getAllKeys(range, BATCH)),
              done(store.getAll(range, BATCH)),
            ]);
            keys.forEach((key, i) => {
              const pending = [];
              const tree = encode(values[i], pending);
              const id = text(encode(key, []));
              for (const [blob] of pending) size += blob.size * 1.4;
              if (pending.length) {
                blobs.push(...pending);
                trees.push([rows, id, tree]);
                rows[id] = null;
              } else {
                rows[id] = text(tree);
                size += rows[id].length;
              }
              size += id.length;
            });
            if (size > LIMIT) throw new Error("Database is too large");
            if (keys.length < BATCH) break;
            range = IDBKeyRange.lowerBound(keys[keys.length - 1], true);
          }
        }
        await ended;
      }
      for (const [blob, slot] of blobs)
        slot.f[1] = new Uint8Array(await blob.arrayBuffer()).toBase64();
      for (const [rows, id, tree] of trees) rows[id] = text(tree);
      return { version: db.version, schema: text(schema), records };
    } finally {
      db.close();
    }
  }

  async function read(part) {
    const state = {
      local: part === "databases" ? base.local : local.all(),
      databases: part === "local" ? base.databases : {},
    };
    if (part === "local") return state;
    for (const { name } of await indexedDB.databases()) {
      try {
        state.databases[text(name)] = await readDatabase(name);
      } catch (error) {
        // Leave the whole database alone. Half a copy is worse than none.
        state.databases[text(name)] = { skip: String(error) };
      }
    }
    return state;
  }

  function diff(from, to) {
    const delta = { local: {}, databases: {} };
    const changes = (before, after, out) => {
      for (const key of Object.keys(after))
        if (before[key] !== after[key]) out[key] = after[key];
      for (const key of Object.keys(before))
        if (!(key in after)) out[key] = null;
      return Object.keys(out).length > 0;
    };
    changes(from.local, to.local, delta.local);
    for (const [name, next] of Object.entries(to.databases)) {
      const last = from.databases[name];
      if (next.skip) continue;
      if (
        !last ||
        last.skip ||
        last.version !== next.version ||
        last.schema !== next.schema
      ) {
        delta.databases[name] = next;
        continue;
      }
      const records = {};
      for (const store of Object.keys(next.records)) {
        const rows = {};
        if (changes(last.records[store], next.records[store], rows))
          records[store] = rows;
      }
      if (Object.keys(records).length)
        delta.databases[name] = { version: next.version, records };
    }
    for (const [name, last] of Object.entries(from.databases))
      if (!(name in to.databases) && !last.skip) delta.databases[name] = null;
    return Object.keys(delta.local).length ||
      Object.keys(delta.databases).length
      ? delta
      : null;
  }

  function writeRecords(transaction, records) {
    for (const [storeName, rows] of Object.entries(records)) {
      const store = transaction.objectStore(JSON.parse(storeName));
      for (const [id, value] of Object.entries(rows)) {
        const key = decode(id);
        if (value === null) store.delete(key);
        else if (store.keyPath === null) store.put(decode(value), key);
        else store.put(decode(value));
      }
    }
  }

  async function remove(name) {
    const gone = done(indexedDB.deleteDatabase(name));
    gone.catch(() => {});
    await Promise.race([
      gone,
      delay(3000).then(() => {
        throw new Error("Database is busy");
      }),
    ]);
  }

  async function writeDatabase(name, next) {
    if (next === null) return remove(name);
    if (next.schema === undefined) {
      const db = await connect(name);
      try {
        if (db.version !== next.version)
          throw new Error("Database version changed");
        const stores = Object.keys(next.records).map((s) => JSON.parse(s));
        const transaction = db.transaction(stores, "readwrite");
        const ended = finished(transaction);
        ended.catch(() => {});
        try {
          writeRecords(transaction, next.records);
        } catch (error) {
          transaction.abort();
          throw error;
        }
        await ended;
      } finally {
        db.close();
      }
      return;
    }
    const current = (await indexedDB.databases()).find((d) => d.name === name);
    if (current && current.version >= next.version) await remove(name);
    // Build the stores and their contents in one upgrade transaction.
    const db = await connect(name, next.version, (db, transaction) => {
      for (const store of [...db.objectStoreNames]) db.deleteObjectStore(store);
      for (const [store, spec] of Object.entries(JSON.parse(next.schema))) {
        const { keyPath, autoIncrement, indexes } = spec;
        const made = db.createObjectStore(store, { keyPath, autoIncrement });
        for (const [index, path, unique, multiEntry] of indexes)
          made.createIndex(index, path, { unique, multiEntry });
      }
      writeRecords(transaction, next.records);
    });
    db.close();
  }

  // Record what was written as the common state, so a later scan reports only
  // the page's own changes.
  async function apply(delta) {
    for (const [key, value] of Object.entries(delta.local)) {
      try {
        local.set(key, value);
        if (value === null) delete base.local[key];
        else base.local[key] = value;
      } catch (error) {
        send({ error: String(error) });
      }
    }
    for (const [id, next] of Object.entries(delta.databases)) {
      const last = base.databases[id];
      if (last?.skip || next?.skip) continue;
      try {
        await writeDatabase(JSON.parse(id), next);
      } catch (error) {
        send({ error: String(error) });
        continue;
      }
      if (next === null) delete base.databases[id];
      else if (next.schema !== undefined) base.databases[id] = next;
      else if (last)
        for (const [store, rows] of Object.entries(next.records))
          for (const [key, value] of Object.entries(rows)) {
            const target = (last.records[store] ??= {});
            if (value === null) delete target[key];
            else target[key] = value;
          }
    }
  }

  async function scan(part) {
    const next = await read(part);
    const delta = diff(base, next);
    base = next;
    if (delta) send({ delta });
  }

  // Wait for a quiet moment, and longer after an expensive pass.
  let wanted = null;
  let cost = 0;
  async function changed(part) {
    if (wanted) {
      if (wanted !== part) wanted = "all";
      return;
    }
    wanted = part;
    await delay(Math.max(150, cost * 4));
    enqueue(async () => {
      const part = wanted;
      wanted = null;
      const start = Date.now();
      await scan(part);
      cost = Date.now() - start;
    });
  }

  function enqueue(run) {
    queue = queue.then(run).catch((error) => send({ error: String(error) }));
    return queue;
  }

  async function handle(message) {
    if ("open" in message) {
      base = await read();
      send({ opened: base });
    } else if ("seed" in message) {
      const { seed, merge } = message;
      const mine = await read();
      const target = { local: { ...seed.local }, databases: {} };
      for (const [name, db] of Object.entries(seed.databases))
        target.databases[name] = mine.databases[name]?.skip
          ? { skip: "local" }
          : db;
      if (merge) {
        target.local = { ...mine.local, ...seed.local };
        for (const [name, db] of Object.entries(mine.databases))
          target.databases[name] ??= db;
      }
      const changes = diff(mine, target);
      base = mine;
      if (changes) await apply(changes);
      send({ seeded: merge ? diff(seed, target) : null });
    } else if ("apply" in message) {
      try {
        await apply(message.apply);
      } finally {
        send({ ack: message.sequence });
      }
    } else if ("snapshot" in message) {
      base = await read();
      send({ snapshot: base });
    } else if ("flush" in message) {
      try {
        await scan();
      } finally {
        send({ flushed: message.flush });
      }
    }
  }

  return (json) => {
    const message = JSON.parse(json);
    if ("scan" in message) changed(message.scan);
    else enqueue(() => handle(message));
  };
}
