// <video>, <audio> and Media Source Extensions. The samples and the decoder
// are the host's (`media.rs`); here are the objects, their events and the clock.
// shortcut: there is no sound output. Audio tracks are accepted and buffered,
// the clock runs and their samples are never decoded; play them when the
// system has an audio device.
(function (w) {
  'use strict';
  const web = w.$iron_web, dom = w.$iron_dom;
  const { dispatch, domError, publish, report } = web;
  const later = (f) => { w.setTimeout(f, 0); };
  const now = () => w.performance.now();
  const sources = Object.create(null);
  let made = 0;

  const emit = (target, name) => later(() => { dispatch(target, new w.Event(name), true); });
  const nullHandlers = (Class, names) => names.split(' ').forEach((n) => { Class.prototype['on' + n] = null; });

  class TimeRanges {
    constructor(flat) { this.$r = flat || []; }
    get length() { return this.$r.length / 2; }
    $at(i, edge) {
      if (!(i >= 0 && i < this.length)) throw domError('IndexSizeError', 'no such range');
      return this.$r[(i >>> 0) * 2 + edge];
    }
    start(i) { return this.$at(i, 0); }
    end(i) { return this.$at(i, 1); }
  }
  class MediaError {
    constructor(code, message) { this.code = code; this.message = message || ''; }
  }
  ['ABORTED', 'NETWORK', 'DECODE', 'SRC_NOT_SUPPORTED'].forEach((name, i) => {
    MediaError['MEDIA_ERR_' + name] = MediaError.prototype['MEDIA_ERR_' + name] = i + 1;
  });

  // `video/webm; codecs="vp9, opus"`: its container and whether it can play.
  function parseType(type) {
    const m = /^\s*(video|audio)\/(webm|mp4)\s*(?:;([^]*))?$/i.exec(String(type));
    if (!m) return null;
    const kind = m[1].toLowerCase(), box = m[2].toLowerCase();
    const list = /codecs\s*=\s*(?:"([^"]*)"|([^;\s]*))/i.exec(m[3] || '');
    const codecs = list ? (list[1] || list[2] || '').split(',').map((c) => c.trim()).filter(Boolean) : [];
    const plays = (codec) => /^opus$/i.test(codec) || (box === 'mp4' && /^mp4a\.40\.\d+$/.test(codec)) ||
      (kind === 'video' && /^(vp9$|vp09\.00\.)/.test(codec) && dom.player('supported', codec));
    let ok = codecs.every(plays);
    // Without codecs a video/mp4 means H.264, which nothing here decodes.
    if (!codecs.length) ok = kind === 'audio' || (box === 'webm' && dom.player('supported', 'vp9'));
    return { box, codecs: codecs.length, ok };
  }
  function canPlay(type) {
    const parsed = parseType(type);
    return !parsed || !parsed.ok ? '' : parsed.codecs ? 'probably' : 'maybe';
  }

  function intersect(a, b) {
    const out = [];
    let i = 0, j = 0;
    while (i < a.length && j < b.length) {
      const start = Math.max(a[i], b[j]), end = Math.min(a[i + 1], b[j + 1]);
      if (start < end) out.push(start, end);
      if (a[i + 1] < b[j + 1]) i += 2; else j += 2;
    }
    return out;
  }

  // ---- Media Source Extensions ----
  class SourceBufferList extends w.EventTarget {
    constructor() { super(); this.length = 0; }
    $set(list) {
      for (let i = list.length; i < this.length; i += 1) delete this[i];
      list.forEach((item, i) => { this[i] = item; });
      this.length = list.length;
    }
    [Symbol.iterator]() { return Array.from({ length: this.length }, (_, i) => this[i])[Symbol.iterator](); }
  }
  nullHandlers(SourceBufferList, 'addsourcebuffer removesourcebuffer');

  class SourceBuffer extends w.EventTarget {
    $alive() {
      if (!this.$parent) throw domError('InvalidStateError', 'the SourceBuffer was removed');
    }
    $idle() {
      this.$alive();
      if (this.$busy) throw domError('InvalidStateError', 'the SourceBuffer is updating');
    }
    $sync(regroup) {
      dom.player('set', this.$id, this.$offset, this.$mode === 'sequence' ? 1 : 0, this.$start, this.$end, regroup ? 1 : 0);
    }
    get updating() { return this.$busy; }
    get mode() { return this.$mode; }
    set mode(mode) {
      if (mode !== 'segments' && mode !== 'sequence') return;
      this.$idle();
      this.$parent.$reopen();
      this.$offset = this.timestampOffset;
      this.$mode = mode;
      this.$sync();
    }
    get timestampOffset() { return this.$mode === 'sequence' && this.$parent ? dom.player('offset', this.$id) : this.$offset; }
    set timestampOffset(value) {
      value = Number(value);
      if (!Number.isFinite(value)) throw new TypeError('timestampOffset is not finite');
      this.$idle();
      this.$parent.$reopen();
      this.$offset = value;
      this.$sync(true);
    }
    get appendWindowStart() { return this.$start; }
    set appendWindowStart(value) {
      value = Number(value);
      this.$idle();
      if (!(value >= 0 && value < this.$end)) throw new TypeError('invalid appendWindowStart');
      this.$offset = this.timestampOffset;
      this.$start = value;
      this.$sync();
    }
    get appendWindowEnd() { return this.$end; }
    set appendWindowEnd(value) {
      value = Number(value);
      this.$idle();
      if (!(value > this.$start)) throw new TypeError('invalid appendWindowEnd');
      this.$offset = this.timestampOffset;
      this.$end = value;
      this.$sync();
    }
    get buffered() {
      this.$alive();
      return new TimeRanges(dom.player('buffered', this.$id, this.$parent.$state === 'ended' ? 1 : 0));
    }
    // Runs `work` as the body of an update: updatestart, work, update, updateend.
    $update(work) {
      const task = ++this.$task;
      this.$busy = true;
      later(() => {
        if (task !== this.$task) return;
        dispatch(this, new w.Event('updatestart'), true);
        work();
      });
    }
    $done(events) {
      this.$busy = false;
      events.forEach((name) => emit(this, name));
    }
    appendBuffer(data) {
      this.$idle();
      if (!(data instanceof ArrayBuffer) && !ArrayBuffer.isView(data)) throw new TypeError('not a BufferSource');
      const parent = this.$parent, element = parent.$element;
      if (element && element.$m && element.$m.error) throw domError('InvalidStateError', 'the media element failed');
      parent.$reopen();
      const bytes = data instanceof ArrayBuffer ? new Uint8Array(data) : data;
      // The host takes the bytes now, so the page may reuse its buffer.
      const out = dom.player('append', this.$id, bytes, element ? element.currentTime : 0);
      if (out[0] === 2) throw domError('QuotaExceededError', 'the SourceBuffer is full');
      this.$update(() => {
        if (out[0] !== 0) {
          dom.player('abort', this.$id);
          this.$sync();
          this.$done(['error', 'updateend']);
          parent.$end('decode');
          return;
        }
        parent.$appended(this, out);
        this.$done(['update', 'updateend']);
        parent.$changed();
      });
    }
    abort() {
      this.$alive();
      if (this.$parent.$state !== 'open') throw domError('InvalidStateError', 'the MediaSource is not open');
      if (this.$removing) throw domError('InvalidStateError', 'a range is being removed');
      if (this.$busy) {
        this.$task += 1;
        this.$done(['abort', 'updateend']);
      }
      this.$offset = this.timestampOffset;
      dom.player('abort', this.$id);
      this.$start = 0;
      this.$end = Infinity;
      this.$sync();
    }
    remove(start, end) {
      this.$idle();
      start = Number(start); end = Number(end);
      const duration = this.$parent.$duration;
      if (Number.isNaN(duration) || !(start >= 0 && start <= duration) || !(end > start)) {
        throw new TypeError('invalid range');
      }
      this.$parent.$reopen();
      this.$removing = true;
      this.$update(() => {
        dom.player('remove', this.$id, start, end);
        this.$removing = false;
        this.$done(['update', 'updateend']);
        this.$parent.$changed();
      });
    }
    changeType(type) {
      const parsed = parseType(type);
      if (String(type) === '') throw new TypeError('no type');
      this.$idle();
      if (!parsed || !parsed.ok) throw domError('NotSupportedError', 'the type cannot be played');
      this.$parent.$reopen();
      dom.player('type', this.$id, parsed.box);
    }
  }
  nullHandlers(SourceBuffer, 'updatestart update updateend error abort');

  class MediaSource extends w.EventTarget {
    constructor() {
      super();
      this.$state = 'closed';
      this.$duration = NaN;
      this.$element = null;
      this.$list = [];
      this.$buffers = new SourceBufferList();
      this.$active = new SourceBufferList();
    }
    static isTypeSupported(type) { const p = parseType(type); return !!p && p.ok; }
    static get canConstructInDedicatedWorker() { return false; }
    get readyState() { return this.$state; }
    get sourceBuffers() { return this.$buffers; }
    get activeSourceBuffers() { return this.$active; }
    get duration() { return this.$state === 'closed' ? NaN : this.$duration; }
    set duration(value) {
      value = Number(value);
      if (!(value >= 0)) throw new TypeError('invalid duration');
      this.$writable();
      const highest = this.$list.reduce((max, b) => {
        const r = b.buffered;
        return r.length ? Math.max(max, r.end(r.length - 1)) : max;
      }, 0);
      if (value < highest - 0.1) throw domError('InvalidStateError', 'media is buffered past it');
      this.$setDuration(value);
    }
    $setDuration(value) {
      if (Object.is(value, this.$duration)) return;
      this.$duration = value;
      if (this.$element) this.$element.$duration(value);
    }
    $writable() {
      if (this.$state !== 'open') throw domError('InvalidStateError', 'the MediaSource is not open');
      if (this.$list.some((b) => b.$busy)) throw domError('InvalidStateError', 'a SourceBuffer is updating');
    }
    addSourceBuffer(type) {
      if (String(type) === '') throw new TypeError('no type');
      const parsed = parseType(type);
      if (!parsed || !parsed.ok) throw domError('NotSupportedError', 'the type cannot be played: ' + type);
      if (this.$state !== 'open') throw domError('InvalidStateError', 'the MediaSource is not open');
      const id = dom.player('new', parsed.box);
      if (!id) throw domError('QuotaExceededError', 'too many SourceBuffers');
      const buffer = new SourceBuffer();
      Object.assign(buffer, { $id: id, $parent: this, $busy: false, $task: 0, $mode: 'segments', $offset: 0,
        $start: 0, $end: Infinity, $tracks: null, $removing: false });
      this.$list.push(buffer);
      this.$buffers.$set(this.$list);
      emit(this.$buffers, 'addsourcebuffer');
      return buffer;
    }
    removeSourceBuffer(buffer) {
      const at = this.$list.indexOf(buffer);
      if (at < 0) throw domError('NotFoundError', 'not a SourceBuffer of this MediaSource');
      if (buffer.$busy) {
        buffer.$task += 1;
        buffer.$done(['abort', 'updateend']);
      }
      this.$list.splice(at, 1);
      this.$drop(buffer);
      this.$buffers.$set(this.$list);
      this.$activate();
      emit(this.$buffers, 'removesourcebuffer');
      this.$changed();
    }
    $drop(buffer) {
      buffer.$parent = null;
      dom.player('free', buffer.$id);
    }
    endOfStream(error) {
      if (error !== undefined && error !== 'network' && error !== 'decode') throw new TypeError('invalid error');
      this.$writable();
      this.$end(error);
    }
    $end(error) {
      if (this.$state !== 'open') return;
      this.$state = 'ended';
      emit(this, 'sourceended');
      const element = this.$element;
      if (error) {
        if (element) element.$fail(element.$m.ready ? (error === 'network' ? 2 : 3) : 4);
        return;
      }
      const r = this.$ranges();
      if (r.length) this.$setDuration(r[r.length - 1]);
      this.$changed();
    }
    $reopen() {
      if (this.$state !== 'ended') return;
      this.$state = 'open';
      emit(this, 'sourceopen');
    }
    setLiveSeekableRange(start, end) {
      if (this.$state !== 'open') throw domError('InvalidStateError', 'the MediaSource is not open');
      if (!(start >= 0 && start <= end)) throw new TypeError('invalid range');
      this.$live = [+start, +end];
    }
    clearLiveSeekableRange() {
      if (this.$state !== 'open') throw domError('InvalidStateError', 'the MediaSource is not open');
      this.$live = null;
    }
    $activate() {
      const active = this.$list.filter((b) => b.$tracks);
      const added = active.length > this.$active.length;
      const changed = active.length !== this.$active.length;
      this.$active.$set(active);
      if (changed) emit(this.$active, added ? 'addsourcebuffer' : 'removesourcebuffer');
    }
    $ranges() {
      const ended = this.$state === 'ended' ? 1 : 0;
      let all = null;
      this.$list.filter((b) => b.$tracks).forEach((b) => {
        const r = dom.player('buffered', b.$id, ended);
        all = all ? intersect(all, r) : r;
      });
      return all || [];
    }
    $appended(buffer, out) {
      if (out[1]) {
        buffer.$tracks = out.slice(4);
        this.$activate();
        // The element knows the media once every buffer has its tracks.
        if (this.$list.every((b) => b.$tracks)) {
          if (Number.isNaN(this.$duration)) this.$setDuration(out[2] >= 0 ? out[2] : Infinity);
          if (this.$element) {
            const video = this.$list.find((b) => b.$tracks.some((t) => t[0] === 1));
            this.$element.$metadata(video ? video.$id : 0, video ? video.$tracks : []);
          }
        }
      }
      if (out[3] > this.$duration) this.$setDuration(out[3]);
    }
    $changed() { if (this.$element) this.$element.$update(); }
    $attach(element) {
      this.$element = element;
      this.$state = 'open';
      emit(this, 'sourceopen');
    }
    $detach() {
      this.$element = null;
      this.$state = 'closed';
      this.$duration = NaN;
      this.$list.forEach((b) => { b.$task += 1; b.$busy = false; this.$drop(b); });
      this.$list = [];
      this.$buffers.$set([]);
      this.$active.$set([]);
      emit(this.$active, 'removesourcebuffer');
      emit(this.$buffers, 'removesourcebuffer');
      emit(this, 'sourceclose');
    }
  }
  nullHandlers(MediaSource, 'sourceopen sourceended sourceclose');

  const create = w.URL.createObjectURL, revoke = w.URL.revokeObjectURL;
  w.URL.createObjectURL = function createObjectURL(object) {
    if (!(object instanceof MediaSource)) return create.call(w.URL, object);
    made += 1;
    const url = 'blob:' + w.location.origin + '/media-' + made + '-' + Math.random().toString(36).slice(2);
    sources[url] = object;
    return url;
  };
  w.URL.revokeObjectURL = function revokeObjectURL(url) {
    delete sources[url];
    revoke.call(w.URL, url);
  };
  Object.entries({ MediaSource, SourceBuffer, SourceBufferList, TimeRanges, MediaError })
    .forEach(([name, value]) => publish(name, value));

  // ---- the element ----
  // Downloads the host has to make: [element, address, buffer or 0].
  const wanted = [];
  w.$iron_next_media = () => wanted.shift() || null;

  function state(el) {
    return el.$m || (el.$m = { token: 0, ready: 0, network: 0, paused: true, rate: 1, defaultRate: 1, volume: 1,
      muted: null, time: 0, at: 0, running: false, duration: NaN, width: 0, height: 0, buffer: 0, own: 0,
      source: null, error: null, seeking: false, ended: false, loaded: false, auto: true, plays: [],
      callbacks: [], timer: 0, src: '', connected: false, shown: 0, painted: 0, start: 0 });
  }
  // Events of an earlier load are dropped.
  function fire(el, name) {
    const token = state(el).token;
    later(() => { if (el.$m.token === token) dispatch(el, new w.Event(name), true); });
  }
  const clock = (m) => (m.running ? m.time + (now() - m.at) / 1000 * m.rate : m.time);
  function setClock(m, time, running) {
    m.time = time;
    m.at = now();
    m.running = running;
  }
  function settle(m, error) {
    m.plays.splice(0).forEach((p) => (error ? p.reject(error) : p.resolve()));
  }
  function ranges(el) {
    const m = state(el);
    if (m.source) return m.source.$ranges();
    return m.own ? dom.player('buffered', m.own, 1) : [];
  }
  const complete = (m) => (m.source ? m.source.$state === 'ended' : true);

  // Whether nobody can see the picture: then it is not decoded.
  function unseen(el, m) {
    if (m.callbacks.length) return false;
    if (dom.player('hidden')) return true;
    if (!el.isConnected) return false;
    if (now() - m.checked < 500) return m.unseen;
    m.checked = now();
    m.unseen = false;
    for (let node = el; node && node.nodeType === 1; node = node.parentElement) {
      if (w.getComputedStyle(node).display === 'none') m.unseen = true;
    }
    return m.unseen;
  }

  function setReady(el, ready) {
    const m = el.$m, old = m.ready;
    if (ready === old) return;
    m.ready = ready;
    if (old >= 1 && ready >= 2 && !m.loaded) { m.loaded = true; fire(el, 'loadeddata'); }
    if (old < 3 && ready >= 3) {
      fire(el, 'canplay');
      if (!m.paused) { fire(el, 'playing'); later(() => settle(m)); }
    }
    if (old < 4 && ready === 4) {
      fire(el, 'canplaythrough');
      if (m.auto && m.paused && el.autoplay) {
        m.paused = false;
        m.auto = false;
        fire(el, 'play');
        fire(el, 'playing');
      }
    }
    if (old >= 3 && ready < 3 && !m.paused && !m.ended && !m.seeking) {
      fire(el, 'timeupdate');
      fire(el, 'waiting');
    }
  }

  // Shows the picture of time `t`; whether more of it is due.
  function picture(el, m, t) {
    if (!m.buffer || (!m.seeking && unseen(el, m))) return { more: false, next: -1 };
    const out = dom.player.call(el, 'frame', m.buffer, t, m.seeking ? 30 : 4);
    if (out[0] & 4) { el.$fail(3); return { more: false, next: -1 }; }
    if (out[0] & 1) {
      if (out[2] !== m.width || out[3] !== m.height) {
        m.width = out[2];
        m.height = out[3];
        fire(el, 'resize');
      }
      m.shown += 1;
      const data = { presentationTime: now(), expectedDisplayTime: now(), width: m.width, height: m.height,
        mediaTime: out[1], presentedFrames: m.shown, processingDuration: 0 };
      const due = m.callbacks.splice(0);
      if (due.length) later(() => due.forEach((c) => { try { c[1](now(), data); } catch (e) { report(e); } }));
    }
    return { more: (out[0] & 2) !== 0, next: out[4] };
  }

  // Brings the element to the present: readiness, picture, end and the next wake.
  function update(el) {
    const m = state(el);
    w.clearTimeout(m.timer);
    m.timer = 0;
    if (m.error || !m.ready) return;
    if (m.connected && !el.isConnected && !m.paused) el.pause();
    m.connected = el.isConnected;
    const r = ranges(el), over = complete(m), duration = m.duration;
    let t = clock(m), end = -1;
    for (let i = 0; i < r.length; i += 2) {
      if (t >= r[i] - 0.25 && t <= r[i + 1] + 0.001) { end = r[i + 1]; break; }
    }
    // The clock stops where the media does.
    if (end >= 0 && t > end) t = end;
    const finished = over && !m.seeking && duration > 0 && t >= duration - 0.02;
    if (finished) t = duration;
    const ready = finished ? 4 : end < 0 ? 1 : over && end >= duration - 0.1 ? 4 : end - t <= 0.02 ? 2 : end - t > 3 ? 4 : 3;
    setClock(m, t, false);
    if (!m.seeking) setReady(el, ready);
    const frame = picture(el, m, t);
    if (m.error) return;
    if (m.seeking && end >= 0 && !frame.more) {
      m.seeking = false;
      fire(el, 'timeupdate');
      fire(el, 'seeked');
      setReady(el, ready);
    }
    if (finished && !m.ended) {
      if (el.loop) { el.$seek(0); return; }
      m.ended = true;
      fire(el, 'timeupdate');
      if (!m.paused) {
        m.paused = true;
        settle(m, domError('AbortError', 'the media ended'));
        fire(el, 'pause');
      }
      fire(el, 'ended');
    }
    const running = !m.paused && !m.seeking && !m.ended && m.ready >= 3 && m.rate > 0;
    setClock(m, t, running);
    let wait = -1;
    if (frame.more) wait = 0;
    else if (running) {
      if (now() - m.updated >= 240 || m.updated === undefined) { m.updated = now(); fire(el, 'timeupdate'); }
      const until = (at) => (at - t) / m.rate * 1000;
      wait = 250;
      if (end > t) wait = Math.min(wait, until(end));
      if (frame.next > t) wait = Math.min(wait, until(frame.next));
      wait = Math.max(wait, 4);
    }
    if (wait >= 0) m.timer = w.setTimeout(() => update(el), wait);
  }

  function fail(el, code) {
    const m = state(el);
    w.clearTimeout(m.timer);
    m.error = new MediaError(code);
    setClock(m, clock(m), false);
    if (code === 4) m.network = 3;
    settle(m, domError('NotSupportedError', 'the media cannot be played'));
    fire(el, 'error');
  }

  function address(el) {
    const own = el.getAttribute('src');
    if (own !== null) return own === '' ? '' : el.src;
    const found = Array.from(el.querySelectorAll('source')).find((s) => {
      const type = s.getAttribute('type');
      return s.getAttribute('src') && (!type || canPlay(type));
    });
    return found ? found.src : '';
  }

  // Picks the resource once the task that asked for it is over.
  function select(el, token) {
    const m = el.$m;
    if (m.token !== token) return;
    const url = address(el);
    if (!url) return fail(el, 4);
    m.src = url;
    const source = sources[url];
    if (source) {
      if (source.$state !== 'closed') return fail(el, 4);
      m.source = source;
      source.$attach(el);
      return;
    }
    m.own = dom.player('new', '');
    if (!m.own) return fail(el, 4);
    if (/^(blob|data):/i.test(url)) {
      const blob = web.local(url);
      if (!blob) return fail(el, 4);
      blob.arrayBuffer().then((data) => {
        if (m.token !== token) return;
        const out = dom.player('append', m.own, new Uint8Array(data), 0);
        downloaded(el, m.own, out);
      }).catch(report);
      return;
    }
    wanted.push([el, url, m.own]);
    // Keeps the event loop turning until the host answers.
    const poll = () => { if (m.token === token && !m.ready && !m.error) w.setTimeout(poll, 40); };
    poll();
  }

  function downloaded(el, buffer, out) {
    const m = el.$m;
    if (!m || buffer !== m.own) return;
    if (out[0] !== 0 || !out[1]) return fail(el, 4);
    m.network = 1;
    fire(el, 'progress');
    el.$duration(out[2] > 0 ? Math.max(out[2], out[3]) : out[3]);
    const video = out.slice(4).some((t) => t[0] === 1);
    el.$metadata(video ? buffer : 0, out.slice(4));
    fire(el, 'suspend');
    update(el);
  }
  w.$iron_media_done = (el, buffer, out) => { if (buffer) downloaded(el, buffer, out); };

  w.$iron_media = function (Media, Video) {
    const members = {
      canPlayType(type) { return canPlay(type); },
      load() {
        const m = state(this);
        m.token += 1;
        w.clearTimeout(m.timer);
        settle(m, domError('AbortError', 'a new load started'));
        if (m.network !== 0) fire(this, 'emptied');
        dom.player.call(this, 'detach');
        if (m.source) m.source.$detach();
        if (m.own) dom.player('free', m.own);
        const time = clock(m);
        Object.assign(m, { ready: 0, network: 0, paused: true, running: false, time: 0, duration: NaN, width: 0,
          height: 0, buffer: 0, own: 0, source: null, error: null, seeking: false, ended: false, loaded: false,
          auto: true, src: '', start: 0, rate: m.defaultRate });
        if (time > 0) fire(this, 'timeupdate');
        const poster = this.getAttribute('poster');
        if (poster) wanted.push([this, this.poster, 0]);
        if (this.getAttribute('src') !== null || this.querySelector('source')) {
          m.network = 2;
          fire(this, 'loadstart');
          const token = m.token;
          later(() => select(this, token));
        }
      },
      play() {
        const m = state(this);
        if (m.error && m.error.code === 4) return Promise.reject(domError('NotSupportedError', 'the media cannot be played'));
        if (m.network === 0) this.load();
        if (m.ended) this.$seek(0);
        const promise = new Promise((resolve, reject) => m.plays.push({ resolve, reject }));
        m.auto = false;
        if (m.paused) {
          m.paused = false;
          fire(this, 'play');
          if (m.ready >= 3) fire(this, 'playing');
          else fire(this, 'waiting');
        }
        if (m.ready >= 3) later(() => settle(m));
        later(() => update(this));
        return promise;
      },
      pause() {
        const m = state(this);
        if (m.network === 0) this.load();
        m.auto = false;
        if (m.paused) return;
        setClock(m, clock(m), false);
        w.clearTimeout(m.timer);
        m.paused = true;
        settle(m, domError('AbortError', 'paused'));
        fire(this, 'timeupdate');
        fire(this, 'pause');
      },
      $fail(code) { fail(this, code); },
      $update() { update(this); },
      $duration(value) {
        const m = state(this);
        if (Object.is(value, m.duration)) return;
        m.duration = value;
        fire(this, 'durationchange');
        if (clock(m) > value) this.$seek(value);
      },
      $metadata(buffer, tracks) {
        const m = state(this);
        const video = tracks.find((t) => t[0] === 1);
        if (video && !dom.player('supported', video[1])) return fail(this, 4);
        m.buffer = buffer;
        if (m.ready) return;
        if (video) {
          m.width = video[2];
          m.height = video[3];
          fire(this, 'resize');
        }
        m.ready = 1;
        fire(this, 'loadedmetadata');
        if (m.start > 0) this.$seek(m.start);
      },
      $seek(time) {
        const m = state(this);
        time = Math.max(0, Number.isNaN(m.duration) ? time : Math.min(time, m.duration));
        m.ended = false;
        m.seeking = true;
        setClock(m, time, false);
        if (m.ready > 1) m.ready = 1;
        dom.player.call(this, 'seek');
        fire(this, 'seeking');
        later(() => update(this));
      },
      fastSeek(time) { this.currentTime = time; },
      get paused() { return state(this).paused; },
      get ended() { return state(this).ended; },
      get seeking() { return state(this).seeking; },
      get duration() { return state(this).duration; },
      get readyState() { return state(this).ready; },
      get networkState() { return state(this).network; },
      get error() { return state(this).error; },
      get currentSrc() { return state(this).src; },
      get currentTime() { const m = state(this); return m.ready ? Math.min(clock(m), m.duration || Infinity) : m.start; },
      set currentTime(value) {
        value = Number(value);
        if (!Number.isFinite(value)) throw new TypeError('currentTime is not finite');
        const m = state(this);
        if (m.ready) this.$seek(value);
        else m.start = value;
      },
      get playbackRate() { return state(this).rate; },
      set playbackRate(value) {
        value = Number(value);
        // shortcut: no reverse playback.
        if (!(value === 0 || (value >= 0.0625 && value <= 16))) throw domError('NotSupportedError', 'unsupported rate');
        const m = state(this);
        setClock(m, clock(m), m.running);
        m.rate = value;
        fire(this, 'ratechange');
        later(() => update(this));
      },
      get defaultPlaybackRate() { return state(this).defaultRate; },
      set defaultPlaybackRate(value) { state(this).defaultRate = Number(value); fire(this, 'ratechange'); },
      get preservesPitch() { return true; },
      set preservesPitch(value) {},
      get volume() { return state(this).volume; },
      set volume(value) {
        value = Number(value);
        if (!(value >= 0 && value <= 1)) throw domError('IndexSizeError', 'volume is outside 0 to 1');
        state(this).volume = value;
        fire(this, 'volumechange');
      },
      get muted() { const m = state(this); return m.muted === null ? this.hasAttribute('muted') : m.muted; },
      set muted(value) { state(this).muted = !!value; fire(this, 'volumechange'); },
      get buffered() { return new TimeRanges(ranges(this)); },
      get seekable() {
        const m = state(this), d = m.duration;
        if (!m.ready) return new TimeRanges();
        if (d === Infinity) {
          const r = ranges(this);
          return new TimeRanges(r.length ? [r[0], r[r.length - 1]] : []);
        }
        return new TimeRanges([0, d]);
      },
      get played() { return new TimeRanges(); }
    };
    Object.defineProperties(Media.prototype, Object.getOwnPropertyDescriptors(members));
    Object.defineProperties(Video.prototype, Object.getOwnPropertyDescriptors({
      get videoWidth() { const m = state(this); return m.ready ? m.width : 0; },
      get videoHeight() { const m = state(this); return m.ready ? m.height : 0; },
      requestVideoFrameCallback(callback) {
        if (typeof callback !== 'function') throw new TypeError('the callback is not a function');
        made += 1;
        state(this).callbacks.push([made, callback]);
        return made;
      },
      cancelVideoFrameCallback(id) {
        const m = state(this);
        m.callbacks = m.callbacks.filter((c) => c[0] !== id);
      },
      getVideoPlaybackQuality() {
        return { creationTime: now(), totalVideoFrames: state(this).shown, droppedVideoFrames: 0, corruptedVideoFrames: 0 };
      }
    }));
    ['HAVE_NOTHING', 'HAVE_METADATA', 'HAVE_CURRENT_DATA', 'HAVE_FUTURE_DATA', 'HAVE_ENOUGH_DATA'].forEach((name, i) => {
      Media[name] = Media.prototype[name] = i;
    });
    ['NETWORK_EMPTY', 'NETWORK_IDLE', 'NETWORK_LOADING', 'NETWORK_NO_SOURCE'].forEach((name, i) => {
      Media[name] = Media.prototype[name] = i;
    });
    // What the document itself declares starts once it is read.
    w.$iron_media_scan = () => {
      w.document.querySelectorAll('video, audio').forEach((el) => {
        if (state(el).network === 0) el.load();
      });
    };
  };
})(this);
