(function(decBridge, dateBridge, todayFn, nowFn, freezePrimordials) {
  "use strict";
  const _Object = Object;
  const _freeze = Object.freeze;
  const _create = Object.create;
  const _defineProperty = Object.defineProperty;
  const _getOwnPropertyNames = Object.getOwnPropertyNames;
  const _getOwnPropertySymbols = Object.getOwnPropertySymbols;
  const _getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
  const _getPrototypeOf = Object.getPrototypeOf;
  const _Number = Number;
  const _isFinite = Number.isFinite;
  const _isInteger = Number.isInteger;
  const _EPSILON = Number.EPSILON;
  const _String = String;
  const _Math_abs = Math.abs;
  const _Math_pow = Math.pow;
  const _Math_round = Math.round;
  const _TypeError = TypeError;
  const _RangeError = RangeError;
  const _Function = Function;
  const _Date = Date;
  const _Date_getTime = Date.prototype.getTime;
  const _JSON_stringify = JSON.stringify;
  const _JSON_parse = JSON.parse;
  const _WeakMap = WeakMap;
  const _Set = Set;

  const decBrand = new _WeakMap();

  function getDecRaw(obj) {
    if (obj === null || typeof obj !== "object") {
      return null;
    }
    const val = decBrand.get(obj);
    return val === undefined ? null : val;
  }

  function requireDecSelf(self) {
    const raw = getDecRaw(self);
    if (raw === null) {
      throw new _TypeError("SkraDecimal method called on non-SkraDecimal receiver");
    }
    return raw;
  }

  function toDecStr(v) {
    if (v === null || v === undefined) {
      throw new _TypeError("dec(): null or undefined is not a valid decimal");
    }
    const branded = getDecRaw(v);
    if (branded !== null) {
      return branded;
    }
    if (typeof v === "string") {
      return v.trim();
    }
    if (typeof v === "number") {
      if (!_isFinite(v)) {
        throw new _RangeError("dec(): non-finite number");
      }
      return _String(v);
    }
    if (typeof v === "bigint") {
      return _String(v);
    }
    throw new _TypeError("dec(): unsupported value type " + typeof v);
  }

  const DecProto = {
    add(other) { return makeDecCanonical(decBridge("add", requireDecSelf(this), toDecStr(other), -1)); },
    sub(other) { return makeDecCanonical(decBridge("sub", requireDecSelf(this), toDecStr(other), -1)); },
    mul(other) { return makeDecCanonical(decBridge("mul", requireDecSelf(this), toDecStr(other), -1)); },
    div(other, scale) {
      const sc = scale === undefined ? 6 : _Number(scale);
      if (!_isInteger(sc) || sc < 0 || sc > 6) {
        throw new _RangeError("dec.div(): scale must be integer 0..=6");
      }
      return makeDecCanonical(decBridge("div", requireDecSelf(this), toDecStr(other), sc));
    },
    round(scale) {
      const sc = scale === undefined ? 0 : _Number(scale);
      if (!_isInteger(sc) || sc < 0 || sc > 6) {
        throw new _RangeError("dec.round(): scale must be integer 0..=6");
      }
      return makeDecCanonical(decBridge("round", requireDecSelf(this), "", sc));
    },
    abs() { return makeDecCanonical(decBridge("abs", requireDecSelf(this), "", -1)); },
    neg() { return makeDecCanonical(decBridge("neg", requireDecSelf(this), "", -1)); },
    cmp(other) { return _Number(decBridge("cmp", requireDecSelf(this), toDecStr(other), -1)); },
    eq(other) { return decBridge("cmp", requireDecSelf(this), toDecStr(other), -1) === "0"; },
    lt(other) { return decBridge("cmp", requireDecSelf(this), toDecStr(other), -1) === "-1"; },
    lte(other) { return decBridge("cmp", requireDecSelf(this), toDecStr(other), -1) !== "1"; },
    gt(other) { return decBridge("cmp", requireDecSelf(this), toDecStr(other), -1) === "1"; },
    gte(other) { return decBridge("cmp", requireDecSelf(this), toDecStr(other), -1) !== "-1"; },
    isZero() { return decBridge("is_zero", requireDecSelf(this), "", -1) === "1"; },
    toNumber() { return _Number(requireDecSelf(this)); },
    toString() { return requireDecSelf(this); },
    valueOf() { return _Number(requireDecSelf(this)); },
    toJSON() { return requireDecSelf(this); },
  };

  function makeDecCanonical(canonical) {
    const obj = _create(DecProto);
    decBrand.set(obj, canonical);
    return _freeze(obj);
  }

  function makeDec(rawStr) {
    return makeDecCanonical(decBridge("parse", rawStr, "", -1));
  }

  function dec(v) {
    return makeDec(toDecStr(v));
  }

  function dateAdd(isoDate, days) {
    if (typeof isoDate !== "string") {
      throw new _TypeError("dateAdd(): expected ISO date string YYYY-MM-DD");
    }
    const d = _Number(days);
    if (!_isInteger(d)) {
      throw new _RangeError("dateAdd(): days must be an integer");
    }
    return dateBridge("add_days", isoDate, "", d);
  }

  function dateAddMonths(isoDate, months) {
    if (typeof isoDate !== "string") {
      throw new _TypeError("dateAddMonths(): expected ISO date string YYYY-MM-DD");
    }
    const m = _Number(months);
    if (!_isInteger(m)) {
      throw new _RangeError("dateAddMonths(): months must be an integer");
    }
    return dateBridge("add_months", isoDate, "", m);
  }

  function dateDiffDays(a, b) {
    if (typeof a !== "string" || typeof b !== "string") {
      throw new _TypeError("dateDiffDays(): expected ISO date strings YYYY-MM-DD");
    }
    return _Number(dateBridge("diff_days", a, b, 0));
  }

  function coalesce() {
    for (let i = 0; i < arguments.length; i++) {
      const v = arguments[i];
      if (v !== null && v !== undefined) return v;
    }
    return null;
  }

  function clamp(val, min, max) {
    if (val < min) return min;
    if (val > max) return max;
    return val;
  }

  function round(num, digits) {
    const n = _Number(num);
    if (!_isFinite(n)) {
      throw new _RangeError("round(): non-finite number");
    }
    const d = digits === undefined ? 0 : _Number(digits);
    if (!_isInteger(d) || d < 0 || d > 12) {
      throw new _RangeError("round(): digits must be integer 0..=12");
    }
    if (d === 0 || _Math_abs(n) >= 9007199254740992) {
      return _Math_round(n);
    }
    const factor = _Math_pow(10, d);
    const scaled = (n + _EPSILON) * factor;
    if (!_isFinite(scaled)) {
      return n;
    }
    return _Math_round(scaled) / factor;
  }

  function installRO(name, val) {
    _defineProperty(globalThis, name, {
      value: val,
      writable: false,
      enumerable: true,
      configurable: false,
    });
  }

  installRO("dec", dec);
  installRO("today", todayFn);
  installRO("now", nowFn);
  installRO("dateAdd", dateAdd);
  installRO("dateAddMonths", dateAddMonths);
  installRO("dateDiffDays", dateDiffDays);
  installRO("coalesce", coalesce);
  installRO("clamp", clamp);
  installRO("round", round);

  // Neutralize dynamic code evaluation (`eval`, `Function`, `AsyncFunction`, `GeneratorFunction`).
  function disabledDynamicEval() {
    throw new _TypeError("dynamic code evaluation is disabled in Skra sandbox");
  }
  try { delete globalThis.eval; } catch (_) {}
  try {
    _defineProperty(globalThis, "eval", {
      value: disabledDynamicEval,
      writable: false,
      enumerable: false,
      configurable: false,
    });
  } catch (_) {}

  const fnProtos = [
    _Function.prototype,
    _getPrototypeOf(async function() {}),
    _getPrototypeOf(function*() {}),
    _getPrototypeOf(async function*() {}),
  ];
  for (const proto of fnProtos) {
    if (proto) {
      try {
        _defineProperty(proto, "constructor", {
          value: disabledDynamicEval,
          writable: false,
          enumerable: false,
          configurable: false,
        });
      } catch (_) {}
    }
  }
  try {
    _defineProperty(globalThis, "Function", {
      value: disabledDynamicEval,
      writable: false,
      enumerable: false,
      configurable: false,
    });
  } catch (_) {}

  function deepFreeze(root) {
    const seen = new _Set();
    const stack = [root];
    while (stack.length > 0) {
      const cur = stack.pop();
      if (cur === null || (typeof cur !== "object" && typeof cur !== "function")) {
        continue;
      }
      if (seen.has(cur)) {
        continue;
      }
      seen.add(cur);
      try { _freeze(cur); } catch (_) {}
      try {
        const proto = _getPrototypeOf(cur);
        if (proto && !seen.has(proto)) stack.push(proto);
      } catch (_) {}
      try {
        const names = _getOwnPropertyNames(cur);
        for (let i = 0; i < names.length; i++) {
          const desc = _getOwnPropertyDescriptor(cur, names[i]);
          if (!desc) continue;
          if ("value" in desc && desc.value) stack.push(desc.value);
          if (desc.get) stack.push(desc.get);
          if (desc.set) stack.push(desc.set);
        }
      } catch (_) {}
      try {
        const syms = _getOwnPropertySymbols(cur);
        for (let i = 0; i < syms.length; i++) {
          const desc = _getOwnPropertyDescriptor(cur, syms[i]);
          if (!desc) continue;
          if ("value" in desc && desc.value) stack.push(desc.value);
          if (desc.get) stack.push(desc.get);
          if (desc.set) stack.push(desc.set);
        }
      } catch (_) {}
    }
  }

  deepFreeze(DecProto);
  deepFreeze(disabledDynamicEval);

  if (freezePrimordials) {
    for (const p of fnProtos) {
      deepFreeze(p);
    }
    // Seed iterator & generator prototypes unreachable directly from `globalThis`.
    try { deepFreeze(_getPrototypeOf([][Symbol.iterator]())); } catch (_) {}
    try { deepFreeze(_getPrototypeOf(""[Symbol.iterator]())); } catch (_) {}
    try { deepFreeze(_getPrototypeOf((new Map())[Symbol.iterator]())); } catch (_) {}
    try { deepFreeze(_getPrototypeOf((new _Set())[Symbol.iterator]())); } catch (_) {}
    try { deepFreeze(_getPrototypeOf("".matchAll(/a/g))); } catch (_) {}
    try { deepFreeze(_getPrototypeOf([].values().map(function(x) { return x; }))); } catch (_) {}
    try { deepFreeze(_getPrototypeOf(Iterator.from({ next() { return { done: true }; } }))); } catch (_) {}
    try { deepFreeze(_getPrototypeOf((function*() {}).prototype)); } catch (_) {}
    try { deepFreeze(_getPrototypeOf((async function*() {}).prototype)); } catch (_) {}
    deepFreeze(globalThis);
  }

  return _freeze({
    compileFormula(exprSrc) {
      return new _Function("row", "rel", "ctx", "\"use strict\"; return (\n" + exprSrc + "\n);");
    },
    compileAction(bodySrc) {
      return new _Function("db", "input", "ctx", "\"use strict\";\n" + bodySrc);
    },
    compileRawExpr(exprSrc) {
      return new _Function("\"use strict\"; return (\n" + exprSrc + "\n);");
    },
    freeze(v) {
      return _freeze(v);
    },
    makeDecCanonical(canonical) {
      return makeDecCanonical(canonical);
    },
    unwrapDec(v) {
      return getDecRaw(v);
    },
    bigIntToString(v) {
      return _String(v);
    },
    dateGetTime(v) {
      if (v instanceof _Date) {
        return _Date_getTime.call(v);
      }
      return null;
    },
    jsonStringify(v) {
      return _JSON_stringify(v);
    },
    jsonParse(s) {
      return _JSON_parse(s);
    },
  });
})
