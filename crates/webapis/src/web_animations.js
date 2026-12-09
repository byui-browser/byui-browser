(function (doc, elementProto) {
  function now() {
    var perf = typeof performance !== 'undefined' ? performance : null;
    return perf ? perf.now() : Date.now();
  }
  var live = [];

  function AnimationTimeline() { throw new TypeError('Illegal constructor'); }
  function DocumentTimeline(options) {
    if (!(this instanceof DocumentTimeline)) {
      throw new TypeError("Failed to construct 'DocumentTimeline': Please use the 'new' operator");
    }
    var origin = options && options.originTime ? Number(options.originTime) : 0;
    Object.defineProperty(this, 'currentTime', { get: function () { return now() - origin; }, enumerable: true, configurable: true });
  }
  DocumentTimeline.prototype = Object.create(AnimationTimeline.prototype);
  DocumentTimeline.prototype.constructor = DocumentTimeline;
  var timeline = new DocumentTimeline();

  function normalizeKeyframes(keyframes) {
    if (keyframes === null || keyframes === undefined) return [];
    if (Array.isArray(keyframes)) return keyframes.map(function (k) { return Object.assign({}, k); });
    var out = [];
    Object.keys(keyframes).forEach(function (prop) {
      var values = Array.isArray(keyframes[prop]) ? keyframes[prop] : [keyframes[prop]];
      values.forEach(function (v, i) {
        if (!out[i]) out[i] = {};
        out[i][prop] = v;
      });
    });
    return out;
  }

  function KeyframeEffect(target, keyframes, options) {
    var timing = typeof options === 'number' ? { duration: options } : (options || {});
    this.target = target === undefined ? null : target;
    this.pseudoElement = null;
    this.composite = 'replace';
    this._keyframes = normalizeKeyframes(keyframes);
    this._timing = {
      delay: Number(timing.delay) || 0,
      endDelay: Number(timing.endDelay) || 0,
      fill: timing.fill || 'auto',
      iterationStart: Number(timing.iterationStart) || 0,
      iterations: timing.iterations === undefined ? 1 : Number(timing.iterations),
      duration: timing.duration === undefined ? 'auto' : timing.duration,
      direction: timing.direction || 'normal',
      easing: timing.easing || 'linear'
    };
  }
  KeyframeEffect.prototype.getKeyframes = function () { return this._keyframes.map(function (k) { return Object.assign({}, k); }); };
  KeyframeEffect.prototype.setKeyframes = function (k) { this._keyframes = normalizeKeyframes(k); };
  KeyframeEffect.prototype.getTiming = function () { return Object.assign({}, this._timing); };
  KeyframeEffect.prototype.getComputedTiming = function () {
    var t = this._timing;
    var d = t.duration === 'auto' ? 0 : Number(t.duration);
    var active = d * t.iterations;
    return Object.assign({}, t, { duration: d, activeDuration: active, endTime: t.delay + active + t.endDelay });
  };
  KeyframeEffect.prototype.updateTiming = function (o) { Object.assign(this._timing, o || {}); };

  var animationCount = 0;
  function Animation(effect, tl) {
    this.id = '';
    this.effect = effect === undefined ? null : effect;
    this.timeline = tl === undefined ? timeline : tl;
    this.replaceState = 'active';
    this.pending = false;
    this.onfinish = null;
    this.oncancel = null;
    this.onremove = null;
    this._rate = 1;
    this._hold = null;
    this._start = null;
    this._state = 'idle';
    this._listeners = {};
    this._timer = null;
    this._finishedFired = false;
    this._token = ++animationCount;
    this._resetPromises();
  }
  Animation.prototype._resetPromises = function () {
    var self = this;
    this.ready = Promise.resolve(this);
    this.finished = new Promise(function (resolve, reject) {
      self._resolveFinished = resolve;
      self._rejectFinished = reject;
    });
    this.finished.catch(function () {});
  };
  Animation.prototype._endTime = function () {
    return this.effect ? this.effect.getComputedTiming().endTime : 0;
  };
  Animation.prototype._current = function () {
    if (this._hold !== null) return this._hold;
    if (this._start === null) return null;
    return (this.timeline.currentTime - this._start) * this._rate;
  };
  Object.defineProperty(Animation.prototype, 'currentTime', {
    get: function () { return this._current(); },
    set: function (v) {
      v = Number(v);
      if (this._hold !== null || this._state === 'idle') {
        this._hold = v;
        if (this._state === 'idle') this._state = 'paused';
      } else {
        this._start = this.timeline.currentTime - v / this._rate;
        this._schedule();
      }
    },
    enumerable: true, configurable: true
  });
  Object.defineProperty(Animation.prototype, 'startTime', {
    get: function () { return this._start; },
    set: function (v) { this._start = v === null ? null : Number(v); this._hold = null; this._state = 'running'; this._schedule(); },
    enumerable: true, configurable: true
  });
  Object.defineProperty(Animation.prototype, 'playbackRate', {
    get: function () { return this._rate; },
    set: function (v) {
      var cur = this._current();
      this._rate = Number(v) || 0;
      if (this._hold === null && cur !== null && this._rate !== 0) this._start = this.timeline.currentTime - cur / this._rate;
      this._schedule();
    },
    enumerable: true, configurable: true
  });
  Object.defineProperty(Animation.prototype, 'playState', {
    get: function () {
      if (this._state === 'idle') return 'idle';
      if (this._state === 'paused') return 'paused';
      var cur = this._current();
      var end = this._endTime();
      if (cur !== null && ((this._rate > 0 && cur >= end) || (this._rate < 0 && cur <= 0))) return 'finished';
      return 'running';
    },
    enumerable: true, configurable: true
  });
  Animation.prototype._schedule = function () {
    var self = this;
    if (this._timer !== null) { clearTimeout(this._timer); this._timer = null; }
    if (this._state !== 'running' || this._rate === 0) return;
    var end = this._endTime();
    if (end === Infinity) return;
    var cur = this._current();
    var remaining = this._rate > 0 ? (end - cur) / this._rate : (cur / -this._rate);
    this._timer = setTimeout(function () {
      self._timer = null;
      if (self.playState === 'finished') self._fireFinish();
    }, Math.max(0, remaining));
  };
  Animation.prototype._fireFinish = function () {
    if (this._finishedFired) return;
    this._finishedFired = true;
    this._resolveFinished(this);
    this._dispatch('finish');
  };
  Animation.prototype._dispatch = function (type) {
    var event = { type: type, target: this, currentTarget: this, currentTime: this._current(), timelineTime: this.timeline.currentTime };
    var handler = this['on' + type];
    if (typeof handler === 'function') handler.call(this, event);
    var self = this;
    (this._listeners[type] || []).slice().forEach(function (l) { l.call(self, event); });
  };
  Animation.prototype.addEventListener = function (type, listener) {
    (this._listeners[type] = this._listeners[type] || []).push(listener);
  };
  Animation.prototype.removeEventListener = function (type, listener) {
    var l = this._listeners[type] || [];
    var i = l.indexOf(listener);
    if (i >= 0) l.splice(i, 1);
  };
  Animation.prototype.dispatchEvent = function (event) { this._dispatch(event.type); return true; };
  Animation.prototype.play = function () {
    var cur = this._current();
    var end = this._endTime();
    if (this._state === 'idle' || (this._rate > 0 && cur !== null && cur >= end)) cur = this._rate > 0 ? 0 : end;
    if (cur === null) cur = 0;
    this._finishedFired = false;
    this._state = 'running';
    this._hold = null;
    this._start = this.timeline.currentTime - cur / (this._rate || 1);
    if (live.indexOf(this) < 0) live.push(this);
    this._schedule();
  };
  Animation.prototype.pause = function () {
    if (this._state === 'paused') return;
    var cur = this._current();
    this._hold = cur === null ? 0 : cur;
    this._state = 'paused';
    this._start = null;
    this._schedule();
  };
  Animation.prototype.finish = function () {
    var end = this._endTime();
    if (this._rate > 0 && end === Infinity) throw new DOMException('Cannot finish an infinite animation', 'InvalidStateError');
    this._hold = null;
    this._state = 'running';
    this._start = this.timeline.currentTime - (this._rate > 0 ? end : 0) / this._rate;
    if (this._timer !== null) { clearTimeout(this._timer); this._timer = null; }
    if (live.indexOf(this) < 0) live.push(this);
    this._fireFinish();
  };
  Animation.prototype.cancel = function () {
    if (this._state === 'idle') return;
    if (this._timer !== null) { clearTimeout(this._timer); this._timer = null; }
    this._rejectFinished(new DOMException('The animation was aborted', 'AbortError'));
    this._state = 'idle';
    this._hold = null;
    this._start = null;
    var i = live.indexOf(this);
    if (i >= 0) live.splice(i, 1);
    this._dispatch('cancel');
    this._finishedFired = false;
    this._resetPromises();
  };
  Animation.prototype.reverse = function () { this.playbackRate = -this._rate; this.play(); };
  Animation.prototype.updatePlaybackRate = function (r) { this.playbackRate = r; };
  Animation.prototype.persist = function () {};
  Animation.prototype.commitStyles = function () {};

  elementProto.animate = function (keyframes, options) {
    var anim = new Animation(new KeyframeEffect(this, keyframes, options), timeline);
    if (options && typeof options === 'object' && options.id) anim.id = options.id;
    anim.play();
    return anim;
  };
  elementProto.getAnimations = function () {
    var self = this;
    return live.filter(function (a) { return a.effect && a.effect.target === self; });
  };

  Object.defineProperty(doc, 'timeline', { value: timeline, enumerable: true, configurable: true });
  doc.getAnimations = function () { return live.slice(); };
  doc.activeViewTransition = null;

  function ViewTransition() { throw new TypeError('Illegal constructor'); }
  ViewTransition.prototype.skipTransition = function () {};
  doc.startViewTransition = function (arg) {
    var callback = typeof arg === 'function' ? arg : (arg && arg.update);
    var t = Object.create(ViewTransition.prototype);
    var done = new Promise(function (resolve) {
      resolve(typeof callback === 'function' ? callback() : undefined);
    }).then(function () {});
    t.updateCallbackDone = done;
    t.ready = done.then(function () {});
    t.finished = done.then(function () {});
    t.types = [];
    return t;
  };

  return { Animation: Animation, KeyframeEffect: KeyframeEffect, AnimationTimeline: AnimationTimeline, DocumentTimeline: DocumentTimeline, ViewTransition: ViewTransition };
})
