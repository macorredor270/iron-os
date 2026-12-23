// Intl of IRON Browser, and the `toLocale…` methods over it.
// shortcut: English and Spanish; any other language reads as English.
(function (w) {
  'use strict';
  const NBSP = '\u00a0';
  const two = (n) => (n < 10 ? '0' : '') + n;
  const pick = (value, allowed, fallback, name) => {
    if (value === undefined) return fallback;
    if (!allowed.includes(String(value))) throw new RangeError('Value ' + value + ' out of range for option ' + name);
    return String(value);
  };
  const count = (value, low, high, fallback, name) => {
    if (value === undefined) return fallback;
    value = Math.floor(Number(value));
    if (!(value >= low && value <= high)) throw new RangeError(name + ' value is out of range');
    return value;
  };
  const known = (tag) => /^(en|es)\b/i.test(tag);
  function canonical(locales) {
    const list = locales === undefined ? [] : typeof locales === 'string' || !Array.isArray(locales) ? [locales] : locales;
    return list.map((tag) => {
      tag = String(tag);
      if (!/^[a-z]{2,8}([-_][a-z0-9]{1,8})*$/i.test(tag)) throw new RangeError('Incorrect locale information provided');
      return tag.split(/[-_]/).map((part, i) => (!i ? part.toLowerCase() : part.length === 2 ? part.toUpperCase()
        : part.length === 4 && !/\d/.test(part) ? part[0].toUpperCase() + part.slice(1).toLowerCase() : part.toLowerCase())).join('-');
    });
  }
  function choose(self, locales) {
    const list = canonical(locales), tag = list.find(known) || 'en-US';
    self._locale = tag.split('-u-')[0];
    self._es = tag.startsWith('es');
    // The Spanish of America writes 1,234.5 as English does, Argentina's apart.
    self._comma = self._es && !/-(MX|US|PR|GT|HN|NI|PA|PE|SV|DO|419)\b/.test(tag);
    self._dayFirst = self._es || /-(GB|AU|NZ|IE|IN|ZA)\b/.test(tag);
    self._pads = !self._es && self._dayFirst;
    self._british = /-GB\b/.test(tag);
  }
  const joined = (parts) => parts.map((part) => part.value).join('');
  // As in every browser: callable without `new`, and `format` keeps its object.
  function install(name, Class, bound) {
    const Made = function (...args) { return new Class(...args); };
    Object.defineProperty(Made, 'name', { value: name, configurable: true });
    Made.prototype = Class.prototype;
    Object.defineProperty(Class.prototype, 'constructor', { value: Made, writable: true, configurable: true });
    Object.defineProperty(Class.prototype, Symbol.toStringTag, { value: 'Intl.' + name, configurable: true });
    Made.supportedLocalesOf = (locales) => canonical(locales).filter(known);
    if (bound) {
      const method = Class.prototype['_' + bound];
      Object.defineProperty(Class.prototype, bound, { configurable: true, get() {
        if (!this._bound) this._bound = method.bind(this);
        return this._bound;
      } });
    }
    Intl[name] = Made;
  }
  const Intl = {};

  // ---- numbers ----
  // Digits before and after the point, rounded from the shortest decimal form.
  function digitsOf(value) {
    const [, whole, fraction = '', exponent = 0] = /^(\d+)(?:\.(\d+))?(?:e([+-]\d+))?$/.exec(value);
    let all = whole + fraction, point = whole.length + Number(exponent);
    if (point <= 0) { all = '0'.repeat(1 - point) + all; point = 1; }
    if (point > all.length) all += '0'.repeat(point - all.length);
    return [all.slice(0, point).replace(/^0+(?=\d)/, ''), all.slice(point)];
  }
  function roundTo([whole, fraction], places) {
    if (places >= fraction.length) return [whole, fraction];
    const all = whole + fraction, cut = whole.length + places;
    if (cut < 0) return ['0', ''];
    let head = all.slice(0, cut);
    if (all[cut] >= '5') {
      let at = head.length - 1;
      while (at >= 0 && head[at] === '9') at -= 1;
      const zeros = '0'.repeat(head.length - 1 - at);
      head = at < 0 ? '1' + zeros : head.slice(0, at) + (Number(head[at]) + 1) + zeros;
    }
    const grown = head.length - cut;
    if (places < 0) return [(head || '0') + (head ? '0'.repeat(-places) : ''), ''];
    return [head.slice(0, whole.length + grown), head.slice(whole.length + grown)];
  }
  const signs = {
    en: { USD: '$', EUR: '€', GBP: '£', JPY: '¥', INR: '₹', CNY: 'CN¥', KRW: '₩', BRL: 'R$', MXN: 'MX$', CAD: 'CA$', AUD: 'A$', ILS: '₪', VND: '₫' },
    es: { USD: 'US$', EUR: '€' }
  };
  const home = { MX: 'MXN', AR: 'ARS', CO: 'COP', CL: 'CLP', US: 'USD', GB: 'GBP', CA: 'CAD', AU: 'AUD' };
  const wholeMoney = ['JPY', 'KRW', 'VND', 'CLP', 'PYG', 'ISK', 'UGX', 'XAF', 'XOF'];
  const moneyNames = { en: { USD: ['US dollar', 'US dollars'], EUR: ['euro', 'euros'], GBP: ['British pound', 'British pounds'] },
    es: { USD: ['dólar estadounidense', 'dólares estadounidenses'], EUR: ['euro', 'euros'], GBP: ['libra esterlina', 'libras esterlinas'] } };
  const units = { kilometer: 'km', meter: 'm', centimeter: 'cm', millimeter: 'mm', mile: 'mi', foot: 'ft', inch: 'in',
    yard: 'yd', kilogram: 'kg', gram: 'g', pound: 'lb', ounce: 'oz', liter: 'l', milliliter: 'ml', bit: 'bit', byte: 'byte',
    kilobyte: 'kB', megabyte: 'MB', gigabyte: 'GB', terabyte: 'TB', kilobit: 'kb', megabit: 'Mb', gigabit: 'Gb',
    second: 's', minute: 'min', hour: 'h', day: 'd', millisecond: 'ms', percent: '%', celsius: '°C', fahrenheit: '°F', degree: '°' };
  const englishShort = { second: 'sec', hour: 'hr', day: 'day', week: 'wk', month: 'mth', year: 'yr', degree: 'deg' };
  const spanishLong = { kilometer: 'kilómetros', meter: 'metros', centimeter: 'centímetros', kilogram: 'kilogramos', gram: 'gramos',
    liter: 'litros', second: 'segundos', minute: 'minutos', hour: 'horas', day: 'días', week: 'semanas', month: 'meses', year: 'años',
    byte: 'bytes', kilobyte: 'kilobytes', megabyte: 'megabytes', gigabyte: 'gigabytes', mile: 'millas' };
  const scales = { en: [['K', 'thousand'], ['M', 'million'], ['B', 'billion'], ['T', 'trillion']],
    es: [['mil', 'mil'], ['M', 'millones'], ['mil' + NBSP + 'M', 'mil millones'], ['B', 'billones']] };
  class NumberFormat {
    constructor(locales, options) {
      choose(this, locales);
      const o = options || {}, r = this._r = { locale: this._locale, numberingSystem: 'latn' };
      r.style = pick(o.style, ['decimal', 'percent', 'currency', 'unit'], 'decimal', 'style');
      if (o.currency !== undefined && !/^[a-z]{3}$/i.test(o.currency)) throw new RangeError('Invalid currency code : ' + o.currency);
      if (r.style === 'currency') {
        if (!o.currency) throw new TypeError('Currency code is required with currency style.');
        r.currency = String(o.currency).toUpperCase();
        r.currencyDisplay = pick(o.currencyDisplay, ['symbol', 'narrowSymbol', 'code', 'name'], 'symbol', 'currencyDisplay');
        r.currencySign = pick(o.currencySign, ['standard', 'accounting'], 'standard', 'currencySign');
      }
      if (r.style === 'unit') {
        if (!o.unit) throw new TypeError('Required option "unit" must not be undefined');
        r.unit = String(o.unit);
        r.unitDisplay = pick(o.unitDisplay, ['short', 'narrow', 'long'], 'short', 'unitDisplay');
      }
      r.notation = pick(o.notation, ['standard', 'compact', 'scientific', 'engineering'], 'standard', 'notation');
      if (r.notation === 'compact') r.compactDisplay = pick(o.compactDisplay, ['short', 'long'], 'short', 'compactDisplay');
      r.signDisplay = pick(o.signDisplay, ['auto', 'never', 'always', 'exceptZero', 'negative'], 'auto', 'signDisplay');
      r.useGrouping = o.useGrouping === undefined ? (r.notation === 'compact' ? 'min2' : 'auto') : o.useGrouping;
      r.minimumIntegerDigits = count(o.minimumIntegerDigits, 1, 21, 1, 'minimumIntegerDigits');
      const money = r.style === 'currency' && !wholeMoney.includes(r.currency) ? 2 : 0;
      const given = o.minimumFractionDigits !== undefined || o.maximumFractionDigits !== undefined;
      if (o.minimumSignificantDigits !== undefined || o.maximumSignificantDigits !== undefined) {
        r.minimumSignificantDigits = count(o.minimumSignificantDigits, 1, 21, 1, 'minimumSignificantDigits');
        r.maximumSignificantDigits = count(o.maximumSignificantDigits, r.minimumSignificantDigits, 21, 21, 'maximumSignificantDigits');
      } else if (r.notation !== 'compact' || given) {
        const usual = r.style === 'currency' ? money : r.style === 'percent' ? 0 : 3;
        const max = count(o.maximumFractionDigits, 0, 100, undefined, 'maximumFractionDigits');
        const min = count(o.minimumFractionDigits, 0, 100, undefined, 'minimumFractionDigits');
        r.minimumFractionDigits = min === undefined ? Math.min(r.notation === 'compact' ? 0 : money, max === undefined ? 100 : max) : min;
        r.maximumFractionDigits = max === undefined ? Math.max(usual, r.minimumFractionDigits) : max;
        if (r.minimumFractionDigits > r.maximumFractionDigits) throw new RangeError('maximumFractionDigits value is out of range');
      }
    }
    _round(digits) {
      const r = this._r;
      let max = r.maximumFractionDigits, min = r.minimumFractionDigits;
      if (max === undefined) {
        // Compact keeps two digits at least.
        const most = r.maximumSignificantDigits || Math.max(2, digits[0].length);
        const least = r.minimumSignificantDigits || 1;
        const zeros = digits[0] === '0' ? -/^0*/.exec(digits[1])[0].length : digits[0].length;
        max = most - zeros;
        min = Math.max(0, least - zeros);
      }
      const [whole, fraction] = roundTo(digits, max);
      if (r.maximumFractionDigits === undefined && whole !== '0') min = Math.max(0, (r.minimumSignificantDigits || 1) - whole.length);
      else if (!/[1-9]/.test(fraction) && r.maximumFractionDigits === undefined) min = (r.minimumSignificantDigits || 1) - 1;
      return [whole, fraction.replace(/0+$/, '').padEnd(min, '0')];
    }
    formatToParts(value) {
      const r = this._r, parts = [], es = this._es, add = (type, text) => { if (text) parts.push({ type, value: text }); };
      if (typeof value !== 'bigint') value = typeof value === 'string' && /^\s*-?\d+(\.\d+)?\s*$/.test(value) ? value.trim() : Number(value);
      const number = Number(value), negative = number < 0 || Object.is(number, -0);
      let digits = null, exponent = 0, scale = '';
      if (number === number && isFinite(number)) {
        digits = digitsOf(String(value).replace('-', ''));
        const shift = (by) => { digits = digitsOf(digits[0] + (digits[1] ? '.' + digits[1] : '') + 'e' + (by < 0 ? by : '+' + by)); };
        if (r.style === 'percent') shift(2);
        if (r.notation === 'compact') {
          for (let turn = 0; turn < 2; turn += 1) {
            const rounded = this._round(digits)[0].length;
            const step = Math.min(4 - exponent / 3, Math.floor((rounded - 1) / 3));
            if (step > 0) { shift(-3 * step); exponent += 3 * step; }
          }
          if (exponent) {
            scale = scales[es ? 'es' : 'en'][exponent / 3 - 1][r.compactDisplay === 'long' ? 1 : 0];
            // Spanish counts a thousand millions, not a billion.
            if (es && exponent === 9 && r.compactDisplay === 'short') { shift(3); scale = 'M'; }
            if (this._british && r.compactDisplay === 'short') scale = { K: 'k', M: 'm', B: 'bn', T: 'tn' }[scale];
          }
        } else if (r.notation !== 'standard' && number) {
          exponent = digits[0] === '0' ? -/^0*/.exec(digits[1])[0].length - 1 : digits[0].length - 1;
          if (r.notation === 'engineering') exponent = Math.floor(exponent / 3) * 3;
          shift(-exponent);
        }
        digits = this._round(digits);
      }
      const zero = digits ? !/[1-9]/.test(digits[0] + digits[1]) : false, show = r.signDisplay;
      const minus = negative && show !== 'never' && !(zero && (show === 'exceptZero' || show === 'negative'));
      const plus = !negative && (show === 'always' || (show === 'exceptZero' && !zero && number === number));
      const accounting = minus && r.currencySign === 'accounting' && !es;
      if (accounting) add('literal', '(');
      else if (minus) add('minusSign', '-');
      else if (plus) add('plusSign', '+');
      const plural = digits && digits[0] === '1' && !digits[1] ? 0 : 1;
      let sign = null;
      if (r.style === 'currency') {
        const own = home[this._locale.slice(-2)] === r.currency && (es || r.currency !== 'EUR');
        const symbol = this._british && /^(USD|JPY)$/.test(r.currency) ? r.currency.slice(0, 2) + signs.en[r.currency]
          : signs[es ? 'es' : 'en'][r.currency];
        if (r.currencyDisplay === 'name') sign = [(moneyNames[es ? 'es' : 'en'][r.currency] || [r.currency, r.currency])[plural], true];
        else if (r.currencyDisplay === 'code') sign = [r.currency, false];
        else if (r.currencyDisplay === 'narrowSymbol') sign = [(signs.en[r.currency] || (own ? '$' : r.currency)).replace(/^[A-Z]+(?=[$¥])/, ''), false];
        else sign = [own && !signs.en[r.currency] ? '$' : own ? signs.en[r.currency].replace(/^[A-Z]+/, '') : symbol || r.currency, false];
      }
      const before = sign && !sign[1] && !this._comma;
      if (before) {
        add('currency', sign[0]);
        if (/[A-Z]$/.test(sign[0])) add('literal', NBSP);
      }
      if (!digits) add(number === number ? 'infinity' : 'nan', number === number ? '∞' : 'NaN');
      else {
        let whole = digits[0].padStart(r.minimumIntegerDigits, '0');
        const least = r.useGrouping === 'min2' || (this._comma && r.useGrouping !== 'always' && r.useGrouping !== true) ? 4 : 3;
        const groups = [];
        if (r.useGrouping !== false && r.useGrouping !== 'false' && whole.length > least) {
          for (; whole.length > 3; whole = whole.slice(0, -3)) groups.unshift(whole.slice(-3));
        }
        add('integer', whole);
        groups.forEach((group) => { add('group', this._comma ? '.' : ','); add('integer', group); });
        if (digits[1]) { add('decimal', this._comma ? ',' : '.'); add('fraction', digits[1]); }
      }
      if (scale) {
        if (es || r.compactDisplay === 'long') add('literal', es ? NBSP : ' ');
        add('compact', scale === 'millones' && !plural ? 'millón' : scale === 'billones' && !plural ? 'billón' : scale);
      } else if (r.notation === 'scientific' || r.notation === 'engineering') {
        add('exponentSeparator', 'E');
        if (exponent < 0) add('exponentMinusSign', '-');
        add('exponentInteger', String(Math.abs(exponent)));
      }
      if (r.style === 'percent') {
        if (es) add('literal', NBSP);
        add('percentSign', '%');
      }
      if (sign && !before) { add('literal', sign[1] ? ' ' : NBSP); add('currency', sign[0]); }
      if (r.style === 'unit') {
        const [unit, per] = r.unit.split('-per-');
        let name = r.unitDisplay === 'long' ? (es ? spanishLong[unit] || unit
          : unit === 'foot' && plural ? 'feet' : unit === 'inch' && plural ? 'inches' : unit === 'celsius' ? 'degree' + (plural ? 's' : '') + ' Celsius' : unit + (plural ? 's' : ''))
          : !es && r.unitDisplay === 'short' && englishShort[unit]
            ? englishShort[unit] + (plural && /^(day|week|month|year)$/.test(unit) ? 's' : '') : units[unit] || unit;
        if (es && !plural && r.unitDisplay === 'long') name = name === 'meses' ? 'mes' : name.replace(/s$/, '');
        if (per) name = unit === 'mile' && per === 'hour' ? 'mph' : name + (r.unitDisplay === 'long' ? (es ? ' por ' : ' per ') + per : '/' + (units[per] || per));
        if (!/^[%°]/.test(name) && !(r.unitDisplay === 'narrow' && !es)) add('literal', es && r.unitDisplay !== 'long' ? NBSP : ' ');
        add('unit', name);
      }
      if (accounting) add('literal', ')');
      return parts;
    }
    _format(value) { return joined(this.formatToParts(value)); }
    formatRange(from, to) { return this._format(from) + (this._es ? '-' : '–') + this._format(to); }
    resolvedOptions() { return { ...this._r }; }
  }
  install('NumberFormat', NumberFormat, 'format');

  // ---- dates ----
  const months = { en: ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'],
    es: ['enero', 'febrero', 'marzo', 'abril', 'mayo', 'junio', 'julio', 'agosto', 'septiembre', 'octubre', 'noviembre', 'diciembre'] };
  const days = { en: ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'],
    es: ['domingo', 'lunes', 'martes', 'miércoles', 'jueves', 'viernes', 'sábado'] };
  // Minutes ahead of UTC, and whose summer time: E(urope), U(nited States).
  // shortcut: today's rules of the zones pages use most; others read as UTC.
  const zones = { UTC: [0], GMT: [0], 'Etc/UTC': [0], 'Etc/GMT': [0], 'Europe/London': [0, 'E'], 'Europe/Dublin': [0, 'E'],
    'Europe/Lisbon': [0, 'E'], 'Atlantic/Canary': [0, 'E'], 'Europe/Madrid': [60, 'E'], 'Europe/Paris': [60, 'E'],
    'Europe/Berlin': [60, 'E'], 'Europe/Rome': [60, 'E'], 'Europe/Amsterdam': [60, 'E'], 'Europe/Brussels': [60, 'E'],
    'Europe/Vienna': [60, 'E'], 'Europe/Zurich': [60, 'E'], 'Europe/Stockholm': [60, 'E'], 'Europe/Oslo': [60, 'E'],
    'Europe/Copenhagen': [60, 'E'], 'Europe/Warsaw': [60, 'E'], 'Europe/Prague': [60, 'E'], 'Europe/Athens': [120, 'E'],
    'Europe/Helsinki': [120, 'E'], 'Europe/Kiev': [120, 'E'], 'Europe/Kyiv': [120, 'E'], 'Europe/Istanbul': [180],
    'Europe/Moscow': [180], 'America/New_York': [-300, 'U'], 'America/Toronto': [-300, 'U'], 'America/Chicago': [-360, 'U'],
    'America/Denver': [-420, 'U'], 'America/Phoenix': [-420], 'America/Los_Angeles': [-480, 'U'],
    'America/Anchorage': [-540, 'U'], 'Pacific/Honolulu': [-600], 'America/Mexico_City': [-360], 'America/Bogota': [-300],
    'America/Lima': [-300], 'America/Caracas': [-240], 'America/Sao_Paulo': [-180], 'America/Argentina/Buenos_Aires': [-180],
    'Asia/Dubai': [240], 'Asia/Karachi': [300], 'Asia/Kolkata': [330], 'Asia/Calcutta': [330], 'Asia/Bangkok': [420],
    'Asia/Jakarta': [420], 'Asia/Shanghai': [480], 'Asia/Hong_Kong': [480], 'Asia/Singapore': [480], 'Asia/Taipei': [480],
    'Asia/Tokyo': [540], 'Asia/Seoul': [540], 'Australia/Brisbane': [600] };
  function offsetOf(zone, date) {
    const fixed = /^([+-])(\d\d):?(\d\d)$/.exec(zone);
    if (fixed) return (fixed[1] === '-' ? -1 : 1) * (Number(fixed[2]) * 60 + Number(fixed[3]));
    const [base, summer] = zones[zone] || [0], year = date.getUTCFullYear();
    if (!summer) return base;
    // The n-th Sunday of a month, or the last one, at an hour of UTC.
    const sunday = (month, nth, hour) => {
      const first = new Date(Date.UTC(year, month, nth ? 1 : 31)).getUTCDay();
      return Date.UTC(year, month, nth ? 1 + (7 - first) % 7 + 7 * (nth - 1) : 31 - first, hour);
    };
    const hour = 2 - base / 60;
    const [from, to] = summer === 'E' ? [sunday(2, 0, 1), sunday(9, 0, 1)] : [sunday(2, 2, hour), sunday(10, 1, hour - 1)];
    return base + (date.getTime() >= from && date.getTime() < to ? 60 : 0);
  }
  const zoneNames = { 0: ['W'], 60: ['C', 'Central European', 'de Europa central'], 120: ['E', 'Eastern European', 'de Europa oriental'],
    '-300': ['E', 'Eastern', 'oriental'], '-360': ['C', 'Central', 'central'], '-420': ['M', 'Mountain', 'de las Montañas'],
    '-480': ['P', 'Pacific', 'del Pacífico'], '-540': ['AK', 'Alaska', 'de Alaska'] };
  const styles = { full: { weekday: 'long', year: 'numeric', month: 'long', day: 'numeric' },
    long: { year: 'numeric', month: 'long', day: 'numeric' }, medium: { year: 'numeric', month: 'short', day: 'numeric' },
    short: { year: '2-digit', month: 'numeric', day: 'numeric' } };
  const clocks = { full: { hour: 'numeric', minute: '2-digit', second: '2-digit', timeZoneName: 'long' },
    long: { hour: 'numeric', minute: '2-digit', second: '2-digit', timeZoneName: 'short' },
    medium: { hour: 'numeric', minute: '2-digit', second: '2-digit' }, short: { hour: 'numeric', minute: '2-digit' } };
  const dateFields = ['weekday', 'year', 'month', 'day'];
  const timeFields = ['hour', 'minute', 'second', 'fractionalSecondDigits', 'dayPeriod'];
  class DateTimeFormat {
    constructor(locales, options, wanted, usual) {
      choose(this, locales);
      const o = this._o = { ...options };
      if (o.timeZone !== undefined) {
        const zone = Object.keys(zones).find((name) => name.toLowerCase() === String(o.timeZone).toLowerCase());
        if (!zone && !/^([a-z_]+(\/[a-z_+\-0-9]+)+|[a-z]{3,4}(\d[a-z]{3})?|[+-]\d\d:?\d\d)$/i.test(o.timeZone)) {
          throw new RangeError('Invalid time zone specified: ' + o.timeZone);
        }
        o.timeZone = zone || String(o.timeZone);
      }
      const dateStyle = pick(o.dateStyle, Object.keys(styles), undefined, 'dateStyle');
      const timeStyle = pick(o.timeStyle, Object.keys(clocks), undefined, 'timeStyle');
      if (dateStyle || timeStyle) {
        if (dateFields.concat(timeFields).some((name) => o[name] !== undefined)) throw new TypeError("Can't set a field with dateStyle or timeStyle");
        Object.assign(o, dateStyle && styles[dateStyle], timeStyle && clocks[timeStyle]);
        if (dateStyle === 'short' && this._pads) o.day = o.month = '2-digit', o.year = 'numeric';
      } else {
        const asked = (names) => names.some((name) => o[name] !== undefined);
        const need = wanted === 'time' ? !asked(timeFields) : wanted === 'date' ? !asked(dateFields) : !asked(dateFields.concat(timeFields));
        if (need) {
          if (usual !== 'time') o.year = o.month = o.day = 'numeric';
          if (usual) o.hour = o.minute = o.second = 'numeric';
          if (usual === 'date') delete o.hour, delete o.minute, delete o.second;
          if (this._pads && usual !== 'time') o.day = o.month = '2-digit';
        }
      }
      this._twelve = o.hour12 !== undefined ? !!o.hour12 : o.hourCycle ? /^h1[12]$/.test(o.hourCycle)
        : this._es ? /-(MX|CO|US|419)\b/.test(this._locale) : !/-GB\b/.test(this._locale);
    }
    formatToParts(value) {
      const date = value === undefined ? new Date() : new Date(value);
      if (isNaN(date.getTime())) throw new RangeError('Invalid time value');
      const o = this._o, es = this._es, lang = es ? 'es' : 'en', parts = [];
      const shift = o.timeZone === undefined ? -date.getTimezoneOffset() : offsetOf(o.timeZone, date);
      const at = new Date(date.getTime() + shift * 60000);
      const add = (type, text) => { if (parts.length || type !== 'literal') parts.push({ type, value: String(text) }); };
      const sized = (style, n) => (style === '2-digit' ? two(n % 100) : String(n));
      const month = at.getUTCMonth(), worded = /^(long|short|narrow)$/.test(o.month);
      const fields = {
        year: o.year && sized(o.year, at.getUTCFullYear()),
        day: o.day && sized(o.day, at.getUTCDate()),
        month: o.month && (!worded ? sized(o.month, month + 1) : o.month === 'long' ? months[lang][month]
          : o.month === 'narrow' ? months[lang][month][0].toUpperCase()
            : month === 8 && (this._british || (es && this._comma)) ? (es ? 'sept' : 'Sept') : months[lang][month].slice(0, 3))
      };
      const dated = fields.year || fields.month || fields.day;
      if (o.weekday) {
        const name = days[lang][at.getUTCDay()];
        add('weekday', o.weekday === 'long' ? name : o.weekday === 'narrow' ? name[0].toUpperCase() : name.slice(0, 3));
        if (dated) add('literal', this._pads && worded && !fields.year ? ' ' : ', ');
      }
      const between = worded ? (es && o.month === 'long' ? ' de ' : ' ') : '/';
      let first = true;
      (this._dayFirst ? ['day', 'month', 'year'] : ['month', 'day', 'year']).forEach((name) => {
        if (!fields[name]) return;
        if (!first) add('literal', name === 'year' && worded && !this._dayFirst && fields.day ? ', ' : between);
        add(name, fields[name]);
        first = false;
      });
      if (o.hour || o.minute || o.second || o.fractionalSecondDigits) {
        if (parts.length) add('literal', o.month !== 'long' || (es && o.weekday && o.year) ? ', '
          : !es ? ' at ' : (this._twelve ? at.getUTCHours() % 12 : at.getUTCHours()) === 1 ? ' a la ' : ' a las ');
        const hour = at.getUTCHours(), begun = parts.length, colon = () => { if (parts.length > begun) add('literal', ':'); };
        if (o.hour) {
          const n = this._twelve ? (o.hourCycle === 'h11' ? hour % 12 : hour % 12 || 12) : hour;
          add('hour', o.hour === '2-digit' || (!this._twelve && !es) ? two(n) : n);
        }
        if (o.minute) { colon(); add('minute', o.hour || o.second || o.minute === '2-digit' && !o.hour ? two(at.getUTCMinutes()) : at.getUTCMinutes()); }
        if (o.second) { colon(); add('second', o.minute || o.second === '2-digit' ? two(at.getUTCSeconds()) : at.getUTCSeconds()); }
        if (o.fractionalSecondDigits) {
          if (o.second) add('literal', es ? ',' : '.');
          add('fractionalSecond', String(at.getUTCMilliseconds()).padStart(3, '0').slice(0, o.fractionalSecondDigits));
        }
        if (o.hour && this._twelve) {
          add('literal', es ? NBSP : ' ');
          add('dayPeriod', es ? (hour < 12 ? 'a.' : 'p.') + NBSP + 'm.' : hour < 12 ? (this._pads ? 'am' : 'AM') : this._pads ? 'pm' : 'PM');
        }
      }
      if (o.timeZoneName) {
        if (parts.length) add('literal', o.hour ? ' ' : ', ');
        const minutes = Math.abs(shift);
        const name = shift || /^(Europe|Atlantic)/.test(o.timeZone || '') ? this._zoneName(shift)
          : o.timeZoneName === 'long' ? (es ? 'tiempo universal coordinado' : 'Coordinated Universal Time') : 'UTC';
        add('timeZoneName', name
          || 'GMT' + (shift ? (shift < 0 ? '-' : '+') + Math.floor(minutes / 60) + (minutes % 60 ? ':' + two(minutes % 60) : '') : ''));
      }
      return parts;
    }
    // The name of a zone with summer time, `undefined` where people read its
    // offset instead.
    _zoneName(shift) {
      const o = this._o, [base, rules] = zones[o.timeZone] || [0], summer = shift !== base;
      const long = o.timeZoneName === 'long';
      if (!rules) return undefined;
      const [letter, en, es] = zoneNames[base];
      if (long && base) return this._es ? 'hora ' + (summer ? 'de verano' : 'estándar') + ' ' + es : en + (!summer ? ' Standard' : rules === 'U' ? ' Daylight' : ' Summer') + ' Time';
      if (long || (rules === 'U' ? this._locale !== 'en-US' : !(this._british || (this._es && base && this._comma)))) return undefined;
      if (!base) return summer ? (o.timeZone === 'Europe/London' ? 'BST' : undefined) : 'GMT';
      return letter + (rules === 'U' ? (summer ? 'DT' : 'ST') : summer ? 'EST' : 'ET');
    }
    _format(value) { return joined(this.formatToParts(value)); }
    formatRange(from, to) {
      const [a, b] = [this._format(from), this._format(to)];
      return a === b ? a : a + ' – ' + b;
    }
    formatRangeToParts(from, to) {
      const mark = (source) => (part) => ({ ...part, source });
      return [...this.formatToParts(from).map(mark('startRange')), { type: 'literal', value: ' – ', source: 'shared' },
        ...this.formatToParts(to).map(mark('endRange'))];
    }
    resolvedOptions() {
      const out = { locale: this._locale, calendar: 'gregory', numberingSystem: 'latn', timeZone: 'UTC', ...this._o };
      if (this._o.timeZone === undefined) out.timeZone = 'UTC';
      if (this._o.hour) { out.hour12 = this._twelve; out.hourCycle = this._o.hourCycle || (this._twelve ? 'h12' : 'h23'); }
      return out;
    }
  }
  install('DateTimeFormat', DateTimeFormat, 'format');

  // ---- order ----
  const marks = /[\u0300-\u036f]/g;
  class Collator {
    constructor(locales, options) {
      choose(this, locales);
      const o = options || {};
      this._r = { locale: this._locale, usage: pick(o.usage, ['sort', 'search'], 'sort', 'usage'),
        sensitivity: pick(o.sensitivity, ['base', 'accent', 'case', 'variant'], 'variant', 'sensitivity'),
        ignorePunctuation: !!o.ignorePunctuation, collation: 'default',
        numeric: o.numeric === undefined ? /-u-.*kn/.test(String(locales)) : !!o.numeric,
        caseFirst: pick(o.caseFirst, ['upper', 'lower', 'false'], 'false', 'caseFirst') };
    }
    // Letters without case or accents, after digits, after everything else.
    _plain(text) {
      let out = text;
      if (/[^\x00-\x7f]/.test(out)) {
        if (this._es) out = out.replace(/[ñÑ]/g, 'n\uffff');
        out = out.normalize('NFD').replace(marks, '').replace(/ß/g, 'ss');
      }
      if (this._r.ignorePunctuation) out = out.replace(/[\s!-\/:-@\[-`{-~]/g, '');
      return out.toLowerCase().replace(/[:-@\[-`{-~]/g, (c) => String.fromCharCode(c.charCodeAt(0) % 32));
    }
    _compare(a, b) {
      a = String(a); b = String(b);
      if (a === b) return 0;
      const order = (x, y) => (x < y ? -1 : x > y ? 1 : 0), { sensitivity, numeric, caseFirst } = this._r;
      const x = this._plain(a), y = this._plain(b);
      let result = 0;
      if (numeric && /\d/.test(x) && /\d/.test(y)) {
        const left = x.match(/\d+|\D+/g), right = y.match(/\d+|\D+/g);
        for (let i = 0; !result && i < left.length && i < right.length; i += 1) {
          result = /^\d/.test(left[i]) && /^\d/.test(right[i]) ? order(Number(left[i]), Number(right[i])) : order(left[i], right[i]);
        }
        if (!result) result = order(left.length, right.length);
      } else result = order(x, y);
      if (result || sensitivity === 'base') return result;
      if (sensitivity !== 'case') result = order(a.toLowerCase().normalize('NFD'), b.toLowerCase().normalize('NFD'));
      if (result || sensitivity === 'accent') return result;
      // Lower case before upper.
      return caseFirst === 'upper' ? order(a, b) : order(b.normalize('NFD'), a.normalize('NFD'));
    }
    resolvedOptions() { return { ...this._r }; }
  }
  install('Collator', Collator, 'compare');

  // ---- plurals, lists, relative time ----
  class PluralRules {
    constructor(locales, options) {
      choose(this, locales);
      this._ordinal = pick(options && options.type, ['cardinal', 'ordinal'], 'cardinal', 'type') === 'ordinal';
      this._numbers = new NumberFormat(locales, options && { ...options, style: undefined });
    }
    select(value) {
      const n = Number(value);
      if (!this._ordinal) {
        // English says "1.0 stars".
        if (n === 1) return this._es || this._numbers._format(1) === '1' ? 'one' : 'other';
        return this._es && n && n % 1000000 === 0 ? 'many' : 'other';
      }
      if (this._es) return 'other';
      const ten = n % 10, hundred = n % 100;
      return ten === 1 && hundred !== 11 ? 'one' : ten === 2 && hundred !== 12 ? 'two' : ten === 3 && hundred !== 13 ? 'few' : 'other';
    }
    resolvedOptions() {
      return { ...this._numbers.resolvedOptions(), type: this._ordinal ? 'ordinal' : 'cardinal',
        pluralCategories: this._ordinal ? (this._es ? ['other'] : ['few', 'one', 'two', 'other']) : this._es ? ['one', 'many', 'other'] : ['one', 'other'] };
    }
  }
  install('PluralRules', PluralRules);
  class ListFormat {
    constructor(locales, options) {
      choose(this, locales);
      const o = options || {};
      this._r = { locale: this._locale, type: pick(o.type, ['conjunction', 'disjunction', 'unit'], 'conjunction', 'type'),
        style: pick(o.style, ['long', 'short', 'narrow'], 'long', 'style') };
    }
    formatToParts(list) {
      const items = Array.from(list), { type, style } = this._r, parts = [];
      items.forEach((item) => { if (typeof item !== 'string') throw new TypeError('the list takes only strings'); });
      const last = items[items.length - 1] || '';
      let word = type === 'unit' ? '' : this._es
        ? type === 'conjunction' ? (/^h?i(?![aeou])/i.test(last) ? 'e' : 'y') : /^h?o|^8/i.test(last) ? 'u' : 'o'
        : type === 'conjunction' ? (style === 'long' ? 'and' : style === 'short' ? '&' : '') : 'or';
      items.forEach((value, i) => {
        if (i) {
          const final = i === items.length - 1, comma = type === 'unit' && style === 'narrow' ? ' ' : ', ';
          const oxford = !this._es && items.length > 2;
          let glue = comma;
          if (final && word) glue = (oxford ? ', ' : ' ') + word + ' ';
          else if (final && type === 'unit' && this._es && style === 'long') glue = ' y ';
          parts.push({ type: 'literal', value: glue });
        }
        parts.push({ type: 'element', value });
      });
      return parts;
    }
    format(list) { return joined(this.formatToParts(list)); }
    resolvedOptions() { return { ...this._r }; }
  }
  install('ListFormat', ListFormat);
  const spans = { second: ['segundo', 'segundos', 'sec.', 's'], minute: ['minuto', 'minutos', 'min.', 'min'], hour: ['hora', 'horas', 'hr.', 'h'],
    day: ['día', 'días', 'day', 'd'], week: ['semana', 'semanas', 'wk.', 'sem.'], month: ['mes', 'meses', 'mo.', 'm'],
    quarter: ['trimestre', 'trimestres', 'qtr.', 'trim.'], year: ['año', 'años', 'yr.', 'a'] };
  const special = {
    en: { day: ['yesterday', 'today', 'tomorrow'], second: [0, 'now'], minute: [0, 'this minute'], hour: [0, 'this hour'],
      week: ['last week', 'this week', 'next week'], month: ['last month', 'this month', 'next month'],
      quarter: ['last quarter', 'this quarter', 'next quarter'], year: ['last year', 'this year', 'next year'] },
    es: { day: ['ayer', 'hoy', 'mañana'], second: [0, 'ahora'], minute: [0, 'este minuto'], hour: [0, 'esta hora'],
      week: ['la semana pasada', 'esta semana', 'la próxima semana'], month: ['el mes pasado', 'este mes', 'el próximo mes'],
      quarter: ['el trimestre pasado', 'este trimestre', 'el próximo trimestre'], year: ['el año pasado', 'este año', 'el próximo año'] }
  };
  class RelativeTimeFormat {
    constructor(locales, options) {
      choose(this, locales);
      const o = options || {};
      this._r = { locale: this._locale, style: pick(o.style, ['long', 'short', 'narrow'], 'long', 'style'),
        numeric: pick(o.numeric, ['always', 'auto'], 'always', 'numeric'), numberingSystem: 'latn' };
      this._numbers = new NumberFormat(locales);
    }
    formatToParts(value, unit) {
      unit = String(unit).replace(/s$/, '');
      if (!spans[unit]) throw new RangeError('Invalid unit argument for format() \'' + unit + '\'');
      const n = Number(value), es = this._es, long = this._r.style === 'long';
      if (!isFinite(n)) throw new RangeError('Invalid value');
      if (this._r.numeric === 'auto') {
        const word = special[es ? 'es' : 'en'][unit][n + 1] || (es && unit === 'day' && { '-2': 'anteayer', 2: 'pasado mañana' }[n]);
        if (word) return [{ type: 'literal', value: word }];
      }
      const past = n < 0 || Object.is(n, -0), one = Math.abs(n) === 1, [single, many, brief, corto] = spans[unit];
      const digits = this._numbers.formatToParts(Math.abs(n)).map((part) => ({ ...part, unit }));
      let name = es ? (long ? (one ? single : many) : corto) : long || unit === 'day' ? unit + (one ? '' : 's') : unit === 'quarter' && !one ? 'qtrs.' : brief;
      let close = '';
      if (!es && this._r.style === 'narrow') { name = { second: 's', minute: 'min', hour: 'h', day: 'd', week: 'w', month: 'mo', quarter: 'q', year: 'y' }[unit]; close = name; }
      const tail = (close || ' ' + name) + (past && !es ? ' ago' : '');
      const head = es ? (past ? 'hace ' : 'dentro de ') : past ? '' : 'in ';
      return [...(head ? [{ type: 'literal', value: head }] : []), ...digits, { type: 'literal', value: tail }];
    }
    format(value, unit) { return joined(this.formatToParts(value, unit)); }
    resolvedOptions() { return { ...this._r }; }
  }
  install('RelativeTimeFormat', RelativeTimeFormat);

  // ---- segments, locales, names ----
  const joins = /^[\u0300-\u036f\u200d\ufe0e\ufe0f\u20d0-\u20ff]$|^\ud83c[\udffb-\udfff]$/;
  function graphemes(text) {
    const out = [];
    let flags = 0;
    for (const c of text) {
      const last = out[out.length - 1], flag = /^\ud83c[\udde6-\uddff]$/.test(c);
      flags = flag ? flags + 1 : 0;
      if (last && (joins.test(c) || last.endsWith('\u200d') || (flag && flags % 2 === 0) || (last === '\r' && c === '\n'))) out[out.length - 1] += c;
      else out.push(c);
    }
    return out;
  }
  // shortcut: words are runs of letters and digits; no dictionary for the
  // scripts that write without spaces.
  const WORD = /[A-Za-z0-9_\u00aa-\u02af\u0300-\u1fff\u3040-\ud7ff]/;
  class Segmenter {
    constructor(locales, options) {
      choose(this, locales);
      this._r = { locale: this._locale, granularity: pick(options && options.granularity, ['grapheme', 'word', 'sentence'], 'grapheme', 'granularity') };
    }
    segment(text) {
      const input = String(text), { granularity } = this._r, all = [];
      let index = 0;
      const pieces = granularity === 'grapheme' ? graphemes(input) : granularity === 'sentence' ? input.match(/[^.!?\n]*[.!?\n]*\s*/g).filter(Boolean)
        : graphemes(input).reduce((out, c) => {
          const last = out.length - 1, word = WORD.test(c);
          if (last >= 0 && ((word && WORD.test(out[last])) || (/^\s$/.test(c) && /^\s+$/.test(out[last])))) out[last] += c;
          else out.push(c);
          return out;
        }, []).reduce((out, piece, i, list) => {
          // "don't" and "3.5" are one word.
          const last = out.length - 1;
          if (last > 0 && /^['’.]$/.test(out[last]) && WORD.test(piece) && WORD.test(list[i - 2] || '')) {
            const joiner = out.pop();
            out[last - 1] += joiner + piece;
          } else out.push(piece);
          return out;
        }, []);
      pieces.forEach((segment) => {
        const entry = { segment, index, input };
        if (granularity === 'word') entry.isWordLike = WORD.test(segment);
        all.push(entry);
        index += segment.length;
      });
      return { containing: (at = 0) => all.find((entry) => at >= entry.index && at < entry.index + entry.segment.length),
        [Symbol.iterator]: () => all[Symbol.iterator]() };
    }
    resolvedOptions() { return { ...this._r }; }
  }
  install('Segmenter', Segmenter);
  class Locale {
    constructor(tag, options) {
      const [base, extension = ''] = canonical(tag instanceof Locale ? tag.toString() : tag)[0].split('-u-');
      const parts = base.split('-'), o = options || {};
      this.language = o.language || parts[0];
      this.script = o.script || parts.slice(1).find((part) => /^[A-Z][a-z]{3}$/.test(part));
      this.region = o.region || parts.slice(1).find((part) => /^([A-Z]{2}|\d{3})$/.test(part));
      const read = (key) => (new RegExp('(?:^|-)' + key + '-([a-z0-9]{3,8})').exec(extension) || [])[1];
      Object.assign(this, { calendar: o.calendar || read('ca'), numberingSystem: o.numberingSystem || read('nu'),
        hourCycle: o.hourCycle || read('hc'), collation: o.collation || read('co'), numeric: o.numeric || /(^|-)kn/.test(extension) });
      this._extension = extension;
    }
    get baseName() { return [this.language, this.script, this.region].filter(Boolean).join('-'); }
    maximize() { return new Locale(this.baseName, { script: this.script || 'Latn', region: this.region || { en: 'US', es: 'ES' }[this.language] }); }
    minimize() { return new Locale(this.language); }
    getTextInfo() { return { direction: /^(ar|he|fa|ur)$/.test(this.language) ? 'rtl' : 'ltr' }; }
    get textInfo() { return this.getTextInfo(); }
    toString() { return this.baseName + (this._extension ? '-u-' + this._extension : ''); }
  }
  install('Locale', Locale);
  const called = { en: { en: 'English', es: 'Spanish', fr: 'French', de: 'German', it: 'Italian', pt: 'Portuguese', ca: 'Catalan', ja: 'Japanese', zh: 'Chinese',
    US: 'United States', ES: 'Spain', GB: 'United Kingdom', FR: 'France', DE: 'Germany', IT: 'Italy', PT: 'Portugal', MX: 'Mexico', USD: 'US Dollar', EUR: 'Euro', GBP: 'British Pound' },
  es: { en: 'inglés', es: 'español', fr: 'francés', de: 'alemán', it: 'italiano', pt: 'portugués', ca: 'catalán', ja: 'japonés', zh: 'chino',
    US: 'Estados Unidos', ES: 'España', GB: 'Reino Unido', FR: 'Francia', DE: 'Alemania', IT: 'Italia', PT: 'Portugal', MX: 'México', USD: 'dólar estadounidense', EUR: 'euro', GBP: 'libra esterlina' } };
  // shortcut: a few names; any other code comes back as it is.
  class DisplayNames {
    constructor(locales, options) {
      choose(this, locales);
      if (!options || options.type === undefined) throw new TypeError('Required option "type" must not be undefined');
      this._r = { locale: this._locale, style: 'long', fallback: 'code', ...options };
    }
    of(code) { return called[this._es ? 'es' : 'en'][code] || (this._r.fallback === 'none' ? undefined : String(code)); }
    resolvedOptions() { return { ...this._r }; }
  }
  install('DisplayNames', DisplayNames);

  Intl.getCanonicalLocales = canonical;
  Intl.supportedValuesOf = (key) => (key === 'timeZone' ? Object.keys(zones).sort() : key === 'currency' ? Object.keys(signs.en).sort()
    : key === 'unit' ? Object.keys(units).sort() : key === 'calendar' ? ['gregory'] : key === 'numberingSystem' ? ['latn'] : []);
  Object.keys(Intl).forEach((name) => Object.defineProperty(Intl, name, { enumerable: false }));
  Object.defineProperty(Intl, Symbol.toStringTag, { value: 'Intl', configurable: true });
  Object.defineProperty(w, 'Intl', { value: Intl, writable: true, configurable: true });

  // ---- `toLocale…` ----
  const define = (target, methods) => Object.keys(methods).forEach((name) => {
    Object.defineProperty(target, name, { value: methods[name], writable: true, configurable: true });
  });
  const usual = new Collator(), plain = new NumberFormat();
  define(Number.prototype, { toLocaleString(locales, options) {
    return (locales === undefined && options === undefined ? plain : new NumberFormat(locales, options))._format(Number(this));
  } });
  define(BigInt.prototype, { toLocaleString(locales, options) { return new NumberFormat(locales, options)._format(BigInt(this)); } });
  define(String.prototype, { localeCompare(other, locales, options) {
    return (locales === undefined && options === undefined ? usual : new Collator(locales, options))._compare(this, other);
  } });
  const dated = (wanted, defaults) => function (locales, options) {
    return isNaN(this.getTime()) ? 'Invalid Date' : new DateTimeFormat(locales, options, wanted, defaults)._format(this);
  };
  define(Date.prototype, { toLocaleString: dated('any', 'all'), toLocaleDateString: dated('date', 'date'), toLocaleTimeString: dated('time', 'time') });
  define(Array.prototype, { toLocaleString(locales, options) {
    return Array.from(this, (item) => (item === null || item === undefined ? '' : item.toLocaleString(locales, options))).join(',');
  } });
})(window);
