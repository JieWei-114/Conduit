// What a mongosh script finds when it runs in Conduit: db, its collections and cursors, the BSON
// types, print. Every call becomes one MongoDB command handed to `native` (mongo_script.rs), which
// runs it, asks the user first when it is not a read, and keeps the time. Values cross as canonical
// Extended JSON, so each keeps its type.
(function (native) {
  'use strict';
  const { stringify, parse } = JSON;
  const G = globalThis;
  const INT_MAX = 2147483647, INT_MIN = -2147483648, LONG_MAX = 2n ** 63n - 1n, LONG_MIN = -(2n ** 63n);

  class MongoServerError extends Error {
    constructor(e) {
      super(e.message);
      this.name = 'MongoServerError';
      if (e.code != null) this.code = e.code;
      if (e.codeName) this.codeName = e.codeName;
      // which step failed: the panel shows that step's own hints
      Object.defineProperty(this, 'conduitStep', { value: e.step });
    }
  }
  const call = (kind, arg) => {
    const r = parse(native(kind, stringify(arg ?? null)));
    if (r.error) throw new MongoServerError(r.error);
    return r.ok;
  };
  const unsupported = (what) => new Error(`${what} is not supported in Conduit's scripts. Run it in mongosh or Compass, or use db.runCommand({…}).`);

  // ---- BSON types ----
  // Each may be called with or without `new`, as in mongosh.
  const type = (name, make, proto) => {
    const F = function (...a) {
      const o = Object.create(F.prototype);
      make.call(o, ...a);
      return o;
    };
    Object.defineProperty(F, 'name', { value: name });
    for (const k of Reflect.ownKeys(proto)) Object.defineProperty(F.prototype, k, { ...Object.getOwnPropertyDescriptor(proto, k), enumerable: false });
    return F;
  };
  const field = (o, k, value) => Object.defineProperty(o, k, { value, enumerable: true });

  const ObjectId = type('ObjectId', function (v) {
    if (v === undefined) v = call('oid');
    const hex = v instanceof ObjectId ? v.hex : String(v).toLowerCase();
    if (!/^[0-9a-f]{24}$/.test(hex)) throw new TypeError(`ObjectId takes 24 hex characters, not ${stringify(String(v))}`);
    field(this, 'hex', hex);
  }, {
    toString() { return this.hex; },
    toHexString() { return this.hex; },
    toJSON() { return this.hex; },
    get str() { return this.hex; },
    equals(o) { return o != null && String(o).toLowerCase() === this.hex; },
    getTimestamp() { return new Date(parseInt(this.hex.slice(0, 8), 16) * 1000); },
  });
  const Long = type('Long', function (v = 0) {
    if (typeof v === 'number' && !Number.isSafeInteger(v)) throw new TypeError(`NumberLong(${v}): give a whole number, as text when it is beyond 2^53`);
    const n = v instanceof Long ? v.big : BigInt(typeof v === 'object' && v !== null ? String(v) : v);
    if (n > LONG_MAX || n < LONG_MIN) throw new RangeError(`${n} does not fit in 64 bits`);
    Object.defineProperty(this, 'big', { value: n });
  }, {
    toString() { return String(this.big); },
    toJSON() { return String(this.big); },
    toNumber() { return Number(this.big); },
    toInt() { return Number(BigInt.asIntN(32, this.big)); },
    toBigInt() { return this.big; },
    // exact, whatever the size: past 2^53 it is a BigInt, which JavaScript will not mix with a number
    valueOf() { const n = Number(this.big); return Number.isSafeInteger(n) ? n : this.big; },
    equals(o) { return Long(o).big === this.big; },
    compare(o) { const b = Long(o).big; return this.big < b ? -1 : this.big > b ? 1 : 0; },
    add(o) { return Long(this.big + Long(o).big); },
    subtract(o) { return Long(this.big - Long(o).big); },
    multiply(o) { return Long(this.big * Long(o).big); },
  });
  const Int32 = type('Int32', function (v = 0) {
    const n = Number(v);
    if (!Number.isInteger(n) || n > INT_MAX || n < INT_MIN) throw new RangeError(`NumberInt takes a whole number of 32 bits, not ${v}`);
    field(this, 'value', n);
  }, { valueOf() { return this.value; }, toString() { return String(this.value); }, toJSON() { return this.value; } });
  const Double = type('Double', function (v = 0) { field(this, 'value', Number(v)); },
    { valueOf() { return this.value; }, toString() { return String(this.value); }, toJSON() { return this.value; } });
  const Decimal128 = type('Decimal128', function (v = '0') { field(this, 'text', String(v)); },
    { toString() { return this.text; }, toJSON() { return this.text; } });
  const Timestamp = type('Timestamp', function (t = 0, i = 0) {
    if (t && typeof t === 'object') ({ t, i } = t);
    field(this, 't', Number(t));
    field(this, 'i', Number(i ?? 0));
  }, { getHighBits() { return this.t; }, getLowBits() { return this.i; } });
  const Binary = type('Binary', function (sub, base64) { field(this, 'subType', Number(sub)); field(this, 'base64', String(base64)); }, { toString() { return this.base64; } });
  const UUID = type('UUID', function (v) {
    const text = v === undefined ? call('uuid') : String(v).toLowerCase();
    if (!/^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(text)) throw new TypeError(`${stringify(String(v))} is not a UUID`);
    field(this, 'text', text);
  }, { toString() { return this.text; }, toJSON() { return this.text; } });
  // one JavaScript cannot hold as it is (an option such as x, a syntax of PCRE's own)
  const BSONRegExp = type('BSONRegExp', function (pattern, options = '') { field(this, 'pattern', String(pattern)); field(this, 'options', String(options)); }, {});
  // the pattern and options a RegExp was read with: `source` escapes what the stored one does not
  const stored = new WeakMap();
  const MinKey = type('MinKey', function () {}, {});
  const MaxKey = type('MaxKey', function () {}, {});
  const ISODate = (s) => {
    if (s === undefined) return new Date();
    let t = String(s).trim();
    // without a zone it is UTC, as in mongosh
    if (/^\d{4}-\d\d-\d\d[T ]\d\d:\d\d(:\d\d(\.\d+)?)?$/.test(t)) t += 'Z';
    const d = new Date(t.replace(' ', 'T'));
    if (Number.isNaN(d.getTime())) throw new TypeError(`${stringify(String(s))} is not a date ISODate reads`);
    return d;
  };

  // ---- to and from Extended JSON ----
  const number = (n) =>
    Number.isInteger(n) && n <= INT_MAX && n >= INT_MIN && !Object.is(n, -0) ? { $numberInt: String(n) } : { $numberDouble: Object.is(n, -0) ? '-0.0' : String(n) };
  const put = (o, k, value) => Object.defineProperty(o, k, { value, enumerable: true, writable: true, configurable: true });
  const out = (v, at = '', depth = 0) => {
    if (depth > 150) throw new TypeError(`${at.slice(0, 80)}… is nested too deep, or refers to itself`);
    if (v === null) return null;
    switch (typeof v) {
      case 'string': case 'boolean': return v;
      case 'number': return number(v);
      case 'bigint': return { $numberLong: String(Long(v)) };
      // mongosh would send null: a filter or a field then means something nobody wrote
      case 'undefined': throw new TypeError(`${at || 'the value'} is undefined. Nothing was sent; use null if that is what you mean.`);
      case 'function': case 'symbol': throw new TypeError(`${at || 'the value'} is a ${typeof v}, which cannot be sent`);
    }
    if (v instanceof Date) {
      if (Number.isNaN(v.getTime())) throw new TypeError(`${at || 'the value'} is not a valid date`);
      return { $date: { $numberLong: String(v.getTime()) } };
    }
    if (v instanceof BSONRegExp) return { $regularExpression: { pattern: v.pattern, options: v.options } };
    if (v instanceof RegExp && stored.has(v)) return { $regularExpression: stored.get(v) };
    if (v instanceof RegExp) return { $regularExpression: { pattern: v.source, options: [...v.flags].filter((f) => 'imsu'.includes(f)).sort().join('') } };
    if (v instanceof ObjectId) return { $oid: v.hex };
    if (v instanceof Long) return { $numberLong: String(v.big) };
    if (v instanceof Int32) return { $numberInt: String(v.value) };
    if (v instanceof Double) return { $numberDouble: Object.is(v.value, -0) ? '-0.0' : String(v.value) };
    if (v instanceof Decimal128) return { $numberDecimal: v.text };
    if (v instanceof Timestamp) return { $timestamp: { t: v.t, i: v.i } };
    if (v instanceof Binary) return { $binary: { base64: v.base64, subType: v.subType.toString(16).padStart(2, '0') } };
    if (v instanceof UUID) return { $uuid: v.text };
    if (v instanceof MinKey) return { $minKey: 1 };
    if (v instanceof MaxKey) return { $maxKey: 1 };
    if (v instanceof Cursor) throw new TypeError(`${at || 'the value'} is a cursor: add .toArray()`);
    if (v instanceof Map || v instanceof Set) throw new TypeError(`${at || 'the value'} is a ${v.constructor.name}: turn it into an object or an array`);
    const next = (k) => (at ? `${at}.${k}` : String(k));
    if (Array.isArray(v)) return Array.from(v, (x, i) => out(x, next(i), depth + 1));
    const o = {};
    for (const k of Object.keys(v)) put(o, k, out(v[k], next(k), depth + 1));
    return o;
  };
  const back = (v) => {
    if (v === null || typeof v !== 'object') return v;
    if (Array.isArray(v)) return v.map(back);
    const keys = Object.keys(v);
    if (keys.length === 1 && keys[0][0] === '$') {
      const x = v[keys[0]];
      switch (keys[0]) {
        case '$numberInt': case '$numberDouble': return Number(x);
        case '$numberLong': return Long(x);
        case '$numberDecimal': return Decimal128(x);
        case '$oid': return ObjectId(x);
        case '$date': return new Date(typeof x === 'string' ? x : Number(x.$numberLong));
        case '$timestamp': return Timestamp(x.t, x.i);
        case '$binary': return Binary(parseInt(x.subType, 16), x.base64);
        case '$minKey': return MinKey();
        case '$maxKey': return MaxKey();
        case '$regularExpression':
          if (/^[imsu]*$/.test(x.options))
            try {
              const re = new RegExp(x.pattern, x.options);
              stored.set(re, { pattern: x.pattern, options: x.options });
              return re;
            } catch { /* not JavaScript's syntax */ }
          return BSONRegExp(x.pattern, x.options);
        case '$undefined': return null;
      }
    }
    const o = {};
    for (const k of keys) put(o, k, back(v[k]));
    return o;
  };

  // ---- text, as mongosh prints it ----
  const quoted = (s) => (s.includes("'") ? stringify(s) : `'${stringify(s).slice(1, -1).replace(/\\"/g, '"')}'`);
  const show = (v, pad = '', depth = 0) => {
    if (v === null || v === undefined || typeof v === 'number' || typeof v === 'boolean') return Object.is(v, -0) ? '-0' : String(v);
    if (typeof v === 'string') return quoted(v);
    if (typeof v === 'bigint') return `${v}n`;
    if (typeof v === 'function') return `[Function ${v.name || 'anonymous'}]`;
    if (typeof v === 'symbol') return String(v);
    if (v instanceof Date) return Number.isNaN(v.getTime()) ? 'Invalid Date' : `ISODate('${v.toISOString()}')`;
    if (v instanceof RegExp) return String(v);
    if (v instanceof BSONRegExp) return `BSONRegExp(${quoted(v.pattern)}, ${quoted(v.options)})`;
    if (v instanceof Error) return `${v.name}: ${v.message}`;
    if (v instanceof ObjectId) return `ObjectId('${v.hex}')`;
    if (v instanceof Long) return `Long('${v.big}')`;
    if (v instanceof Int32) return String(v.value);
    if (v instanceof Double) return `Double(${v.value})`;
    if (v instanceof Decimal128) return `Decimal128('${v.text}')`;
    if (v instanceof Timestamp) return `Timestamp({ t: ${v.t}, i: ${v.i} })`;
    if (v instanceof Binary) return `Binary.createFromBase64('${v.base64}', ${v.subType})`;
    if (v instanceof UUID) return `UUID('${v.text}')`;
    if (v instanceof MinKey) return 'MinKey()';
    if (v instanceof MaxKey) return 'MaxKey()';
    if (v instanceof Cursor) return show(v.toArray(), pad, depth);
    if (depth > 40) return '…';
    const list = Array.isArray(v);
    const parts = list
      ? v.map((x) => show(x, pad + '  ', depth + 1))
      : Object.keys(v).map((k) => `${/^[A-Za-z_$][\w$]*$/.test(k) ? k : quoted(k)}: ${show(v[k], pad + '  ', depth + 1)}`);
    if (!parts.length) return list ? '[]' : '{}';
    const [a, z] = list ? ['[', ']'] : ['{', '}'];
    const line = `${a} ${parts.join(', ')} ${z}`;
    return line.length + pad.length <= 76 && !line.includes('\n') ? line : `${a}\n${parts.map((p) => `${pad}  ${p}`).join(',\n')}\n${pad}${z}`;
  };
  const print = (...a) => { call('print', a.map((x) => (typeof x === 'string' ? x : show(x))).join(' ')); };

  // ---- commands ----
  const command = (db, cmd) => back(call('cmd', { db, cmd: out(cmd) }));
  const some = (o) => { const r = {}; for (const k of Object.keys(o)) if (o[k] !== undefined) r[k] = o[k]; return r; };
  const doc = (v, what) => {
    if (v === null || typeof v !== 'object' || Array.isArray(v)) throw new TypeError(`${what} must be an object, not ${v === undefined ? 'undefined' : show(v)}`);
    return v;
  };
  const only = (o, allowed, what) => {
    for (const k of Object.keys(o ?? {})) if (!allowed.includes(k)) throw unsupported(`The option ${k} of ${what}`);
    return o ?? {};
  };

  class Cursor {
    constructor(db, cmd, find) {
      const hide = (k, value) => Object.defineProperty(this, k, { value, writable: true });
      hide('_db', db); hide('_cmd', cmd); hide('_find', find); hide('_buf', []); hide('_id', null); hide('_done', false); hide('_maps', []);
      // a method Conduit does not have says so by name
      const self = new Proxy(this, {
        get: (t, k) => {
          if (typeof k === 'symbol' || k in t || k === 'then' || k === 'toJSON') return Reflect.get(t, k, t);
          throw unsupported(`cursor.${k}()`);
        },
      });
      hide('_self', self);
      return self;
    }
    _set(k, v) {
      if (this._id !== null || this._done) throw new Error(`${k} must be set before the cursor is read`);
      if (this._find) this._cmd[k] = v;
      else this._cmd.pipeline = [...this._cmd.pipeline, { [`$${k === 'projection' ? 'project' : k}`]: v }];
      return this._self;
    }
    sort(s) { return this._set('sort', doc(s, 'sort')); }
    limit(n) { return Number(n) === 0 && this._find ? this._self : this._set('limit', Math.abs(Number(n))); }
    skip(n) { return this._set('skip', Number(n)); }
    project(p) { return this._set('projection', doc(p, 'the projection')); }
    projection(p) { return this.project(p); }
    _option(k, v) { this._cmd[k] = v; return this._self; }
    hint(h) { return this._option('hint', h); }
    collation(c) { return this._option('collation', c); }
    comment(c) { return this._option('comment', c); }
    allowDiskUse(on = true) { return this._option('allowDiskUse', on); }
    maxTimeMS(n) { return this._option('maxTimeMS', Number(n)); }
    batchSize() { return this._self; }
    pretty() { return this._self; }
    _fill() {
      if (this._buf.length || this._done) return;
      const r = this._id === null ? call('open', { db: this._db, cmd: out(this._cmd) }) : call('next', this._id);
      this._id = r.id;
      this._done = r.done;
      this._buf = r.docs.map(back);
      if (!this._buf.length && !this._done) this._fill();
    }
    hasNext() { this._fill(); return this._buf.length > 0; }
    tryNext() { this._fill(); return this._buf.length ? this._maps.reduce((x, f) => f(x), this._buf.shift()) : null; }
    next() { if (!this.hasNext()) throw new Error('no more documents: check hasNext() first'); return this.tryNext(); }
    toArray() { const a = []; while (this.hasNext()) a.push(this.tryNext()); return a; }
    forEach(f) { while (this.hasNext()) if (f(this.tryNext()) === false) break; }
    map(f) { this._maps.push(f); return this._self; }
    itcount() { return this.toArray().length; }
    count() {
      if (!this._find) throw unsupported('count() on an aggregate');
      return command(this._db, some({ count: this._cmd.find, query: this._cmd.filter, hint: this._cmd.hint, collation: this._cmd.collation })).n;
    }
    size() {
      if (!this._find) throw unsupported('size() on an aggregate');
      return command(this._db, some({ count: this._cmd.find, query: this._cmd.filter, limit: this._cmd.limit, skip: this._cmd.skip, hint: this._cmd.hint, collation: this._cmd.collation })).n;
    }
    isExhausted() { return this._done && !this._buf.length; }
    close() { if (this._id !== null) call('close', this._id); this._done = true; this._buf = []; }
    *[Symbol.iterator]() { while (this.hasNext()) yield this.tryNext(); }
  }

  const operators = (u) => Array.isArray(u) || (Object.keys(u).length > 0 && Object.keys(u).every((k) => k[0] === '$'));
  const change = (u, name) => {
    if (!Array.isArray(u)) doc(u, `${name}'s update`);
    // without an operator MongoDB would replace the whole document
    if (!operators(u)) throw new TypeError(`${name} needs update operators such as $set. To replace the whole document use replaceOne.`);
    return u;
  };
  const whole = (d, name) => {
    doc(d, `${name}'s document`);
    if (Object.keys(d).some((k) => k[0] === '$')) throw new TypeError(`${name} takes a whole document, not update operators`);
    return d;
  };
  const withId = (d, name) => {
    doc(d, `${name}'s document`);
    return d._id === undefined ? { _id: ObjectId(), ...d } : d;
  };
  const updated = (r) => ({
    acknowledged: true,
    insertedId: r.upserted?.[0]?._id ?? null,
    matchedCount: r.n - (r.upserted?.length ?? 0),
    modifiedCount: r.nModified ?? 0,
    upsertedCount: r.upserted?.length ?? 0,
  });
  const keysName = (keys) => Object.entries(keys).map(([k, v]) => `${k}_${v}`).join('_');
  const UPDATE = ['upsert', 'arrayFilters', 'collation', 'hint', 'writeConcern'];

  class Collection {
    constructor(db, name) { this._db = db; this._name = name; }
    _run(cmd) { return command(this._db, some(cmd)); }
    getName() { return this._name; }
    getFullName() { return `${this._db}.${this._name}`; }
    getDB() { return database(this._db); }
    find(filter = {}, projection, options) {
      const o = only(options, ['sort', 'limit', 'skip', 'hint', 'collation', 'projection', 'allowDiskUse'], 'find');
      return new Cursor(this._db, some({ find: this._name, filter: doc(filter, 'the filter'), ...o, projection: projection ?? o.projection }), true);
    }
    findOne(filter = {}, projection, options) {
      const c = this.find(filter ?? {}, projection, options).limit(1);
      return c.tryNext();
    }
    aggregate(...a) {
      const options = Array.isArray(a[0]) ? a[1] : undefined;
      const pipeline = Array.isArray(a[0]) ? a[0] : a;
      const o = only(options, ['allowDiskUse', 'collation', 'hint', 'let', 'writeConcern'], 'aggregate');
      const c = new Cursor(this._db, some({ aggregate: this._name, pipeline, cursor: {}, ...o }), false);
      // one that writes runs at once, read or not
      if (pipeline.some((s) => s && (s.$out || s.$merge))) c.hasNext();
      return c;
    }
    countDocuments(filter = {}, options) {
      const o = only(options, ['limit', 'skip', 'hint', 'collation'], 'countDocuments');
      const pipeline = [{ $match: doc(filter, 'the filter') }];
      if (o.skip) pipeline.push({ $skip: o.skip });
      if (o.limit) pipeline.push({ $limit: o.limit });
      pipeline.push({ $group: { _id: 1, n: { $sum: 1 } } });
      const r = new Cursor(this._db, some({ aggregate: this._name, pipeline, cursor: {}, hint: o.hint, collation: o.collation }), false).tryNext();
      return r ? Number(r.n) : 0;
    }
    count(filter = {}) { return this._run({ count: this._name, query: doc(filter, 'the filter') }).n; }
    estimatedDocumentCount() { return this._run({ count: this._name }).n; }
    distinct(key, query = {}) { return this._run({ distinct: this._name, key, query: doc(query, 'the filter') }).values; }

    insertOne(d, options) {
      const o = only(options, ['writeConcern'], 'insertOne');
      const x = withId(d, 'insertOne');
      this._run({ insert: this._name, documents: [x], ...o });
      return { acknowledged: true, insertedId: x._id };
    }
    insertMany(docs, options) {
      const o = only(options, ['ordered', 'writeConcern'], 'insertMany');
      if (!Array.isArray(docs) || !docs.length) throw new TypeError('insertMany takes a list of at least one document');
      const all = docs.map((d) => withId(d, 'insertMany'));
      for (let i = 0; i < all.length; i += 1000) this._run({ insert: this._name, documents: all.slice(i, i + 1000), ...o });
      return { acknowledged: true, insertedIds: Object.fromEntries(all.map((d, i) => [i, d._id])) };
    }
    insert(d, options) { return Array.isArray(d) ? this.insertMany(d, options) : this.insertOne(d, options); }
    _update(name, q, u, options, multi) {
      const { writeConcern, ...o } = only(options, UPDATE, name);
      return updated(this._run({ update: this._name, updates: [some({ q: doc(q, `${name}'s filter`), u, multi, ...o })], writeConcern }));
    }
    updateOne(q, u, options) { return this._update('updateOne', q, change(u, 'updateOne'), options, false); }
    updateMany(q, u, options) { return this._update('updateMany', q, change(u, 'updateMany'), options, true); }
    replaceOne(q, d, options) { return this._update('replaceOne', q, whole(d, 'replaceOne'), options, false); }
    update(q, u, options) {
      const { multi, ...o } = options ?? {};
      if (multi) return this.updateMany(q, u, o);
      return operators(doc(u, "update's update")) ? this.updateOne(q, u, o) : this.replaceOne(q, u, o);
    }
    _delete(name, q, options, limit) {
      const { writeConcern, ...o } = only(options, ['collation', 'hint', 'writeConcern'], name);
      return { acknowledged: true, deletedCount: this._run({ delete: this._name, deletes: [{ q: doc(q, `${name}'s filter`), limit, ...o }], writeConcern }).n };
    }
    deleteOne(q, options) { return this._delete('deleteOne', q, options, 1); }
    deleteMany(q, options) { return this._delete('deleteMany', q, options, 0); }
    remove(q, options) {
      const { justOne, ...o } = typeof options === 'object' && options !== null ? options : { justOne: options };
      return justOne ? this.deleteOne(q, o) : this.deleteMany(q, o);
    }
    _modify(name, q, rest, options) {
      const o = only(options, ['sort', 'projection', 'upsert', 'returnDocument', 'returnNewDocument', 'arrayFilters', 'collation', 'hint', 'writeConcern'], name);
      const isNew = rest.remove ? undefined : o.returnDocument === 'after' || o.returnNewDocument === true;
      return this._run({
        findAndModify: this._name, query: doc(q, `${name}'s filter`), ...rest, new: isNew, sort: o.sort, fields: o.projection,
        upsert: o.upsert, arrayFilters: o.arrayFilters, collation: o.collation, hint: o.hint, writeConcern: o.writeConcern,
      }).value;
    }
    findOneAndUpdate(q, u, options) { return this._modify('findOneAndUpdate', q, { update: change(u, 'findOneAndUpdate') }, options); }
    findOneAndReplace(q, d, options) { return this._modify('findOneAndReplace', q, { update: whole(d, 'findOneAndReplace') }, options); }
    findOneAndDelete(q, options) { return this._modify('findOneAndDelete', q, { remove: true }, options); }
    bulkWrite(ops, options) {
      only(options, ['ordered'], 'bulkWrite');
      if (options?.ordered === false) throw unsupported('bulkWrite with ordered: false');
      const r = { acknowledged: true, insertedCount: 0, matchedCount: 0, modifiedCount: 0, deletedCount: 0, upsertedCount: 0 };
      if (!Array.isArray(ops) || !ops.length) throw new TypeError('bulkWrite takes a list of at least one operation');
      for (const op of ops) {
        const name = Object.keys(doc(op, 'an operation of bulkWrite'))[0];
        const { document, filter, update, replacement, ...o } = op[name] ?? {};
        if (name === 'insertOne') { this.insertOne(document); r.insertedCount++; }
        else if (name === 'deleteOne' || name === 'deleteMany') r.deletedCount += this[name](filter, o).deletedCount;
        else if (name === 'updateOne' || name === 'updateMany' || name === 'replaceOne') {
          const x = this[name](filter, name === 'replaceOne' ? replacement : update, o);
          r.matchedCount += x.matchedCount; r.modifiedCount += x.modifiedCount; r.upsertedCount += x.upsertedCount;
        } else throw unsupported(`${name} in bulkWrite`);
      }
      return r;
    }
    createIndex(keys, options) {
      const o = typeof options === 'string' ? { name: options } : (options ?? {});
      const name = o.name ?? keysName(doc(keys, "the index's keys"));
      this._run({ createIndexes: this._name, indexes: [{ key: keys, name, ...o }] });
      return name;
    }
    createIndexes(list, options) { return list.map((k) => this.createIndex(k, options)); }
    getIndexes() { return new Cursor(this._db, { listIndexes: this._name }, true).toArray(); }
    dropIndex(index) { return this._run({ dropIndexes: this._name, index }); }
    drop() { this._run({ drop: this._name }); return true; }
  }

  const collection = (db, name) => {
    const c = new Collection(db, name);
    // a dotted name goes on (db.system.profile); a method Conduit does not have says so by name
    return new Proxy(function () {}, {
      get: (_, k) => {
        if (typeof k === 'symbol' || k === 'then' || k === 'toJSON') return undefined;
        if (k === 'constructor') return Collection;
        return k in c && k !== 'toString' ? (typeof c[k] === 'function' ? c[k].bind(c) : c[k]) : k === 'toString' ? () => `${db}.${name}` : collection(db, `${name}.${k}`);
      },
      set: (_, k) => { throw new TypeError(`${db}.${name}.${String(k)} cannot be set`); },
      ownKeys: () => ['prototype'],
      apply: () => { throw unsupported(`db.${name}()`); },
    });
  };
  const list = (db) => new Cursor(db, { listCollections: 1, nameOnly: true, authorizedCollections: true }, true).toArray().map((c) => c.name).sort();
  const methods = (name) => ({
    getName: () => name,
    getCollection: (c) => collection(name, String(c)),
    getSiblingDB: (d) => database(String(d)),
    getCollectionNames: () => list(name),
    getCollectionInfos: (filter = {}) => new Cursor(name, { listCollections: 1, filter }, true).toArray(),
    runCommand: (c, o) => command(name, typeof c === 'string' ? { [c]: 1, ...o } : c),
    adminCommand: (c) => command('admin', typeof c === 'string' ? { [c]: 1 } : c),
    createCollection: (c, options) => command(name, { create: String(c), ...options }),
    dropDatabase: () => command(name, { dropDatabase: 1 }),
    // reads always come from the primary here, so a script sees what it wrote
    getMongo: () => ({ setReadPref() {}, getReadPrefMode: () => 'primary', getDB: (d) => database(String(d)), getDBNames: names }),
    toString: () => name,
  });
  const names = () => command('admin', { listDatabases: 1, nameOnly: true }).databases.map((d) => d.name);
  const database = (name) => {
    const m = methods(name);
    return new Proxy({}, {
      get: (_, k) => (typeof k === 'symbol' || k === 'then' || k === 'toJSON' ? undefined : Object.hasOwn(m, k) ? m[k] : collection(name, k)),
      set: (_, k) => { throw new TypeError(`db.${String(k)} cannot be set`); },
    });
  };

  // ---- what the script sees ----
  const define = (k, value) => Object.defineProperty(G, k, { value, writable: true, configurable: true, enumerable: false });
  define('db', database(call('dbName')));
  define('use', (name) => { G.db = database(String(name)); });
  define('show', (what) => {
    if (/^(collections|tables)$/.test(what)) return print(list(G.db.getName()).join('\n'));
    if (/^(dbs|databases)$/.test(what)) return print(names().join('\n'));
    throw unsupported(`show ${what}`);
  });
  const types = {
    ObjectId, ObjectID: ObjectId, ISODate, NumberLong: Long, Long, NumberInt: Int32, Int32, Double, NumberDecimal: Decimal128, Decimal128,
    Timestamp, BinData: Binary, Binary, UUID, MinKey, MaxKey, BSONRegExp, MongoServerError,
  };
  for (const k of Object.keys(types)) define(k, types[k]);
  define('print', print);
  define('printjson', (v) => print(show(v)));
  define('tojson', (v) => show(v));
  define('console', { log: print, info: print, warn: print, error: print, debug: print });
  define('EJSON', {
    stringify: (v, replacer, space) => stringify(out(v), null, typeof replacer === 'number' ? replacer : space),
    parse: (s) => back(parse(s)),
  });
  define('sleep', (ms) => { call('sleep', Number(ms) || 0); });
  for (const k of ['load', 'require', 'fetch', 'setTimeout', 'setInterval', 'quit', 'exit', 'rs', 'sh', 'process', 'passwordPrompt'])
    Object.defineProperty(G, k, { configurable: true, get() { throw unsupported(k); }, set(v) { define(k, v); } });

  // The script's last value, shown as mongosh shows it: documents as rows, anything else as text.
  const plain = (v) => v !== null && typeof v === 'object' && (Object.getPrototypeOf(v) === Object.prototype || Object.getPrototypeOf(v) === null);
  return (v, max) => {
    if (v === undefined) return;
    let docs = null, more = false;
    if (v instanceof Cursor) {
      docs = [];
      while (docs.length < max && v.hasNext()) docs.push(v.tryNext());
      more = v.hasNext();
      v.close();
    } else if (Array.isArray(v) && v.length && v.every(plain)) {
      docs = v.slice(0, max);
      more = v.length > max;
    } else if (plain(v)) docs = [v];
    if (docs && docs.every(plain)) return void call('rows', { docs: docs.map((d) => out(some(d))), more });
    if (typeof v === 'function') return; // a function defined last, or db.something without a call
    print(docs ?? v);
  };
})
