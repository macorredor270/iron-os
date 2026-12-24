// The WebGLRenderingContext object, evaluated the first time a page asks for
// one. Everything that draws is in Rust (iron-gl); this side checks argument
// kinds and keeps the wrapper objects.
(function (w, call) {
  'use strict';
  var constants = {};
  ('DEPTH_BUFFER_BIT:100 STENCIL_BUFFER_BIT:400 COLOR_BUFFER_BIT:4000 POINTS:0 LINES:1 LINE_LOOP:2 LINE_STRIP:3 TRIANGLES:4 ' +
  'TRIANGLE_STRIP:5 TRIANGLE_FAN:6 ZERO:0 ONE:1 SRC_COLOR:300 ONE_MINUS_SRC_COLOR:301 SRC_ALPHA:302 ONE_MINUS_SRC_ALPHA:303 ' +
  'DST_ALPHA:304 ONE_MINUS_DST_ALPHA:305 DST_COLOR:306 ONE_MINUS_DST_COLOR:307 SRC_ALPHA_SATURATE:308 FUNC_ADD:8006 ' +
  'BLEND_EQUATION:8009 BLEND_EQUATION_RGB:8009 BLEND_EQUATION_ALPHA:883d FUNC_SUBTRACT:800a FUNC_REVERSE_SUBTRACT:800b ' +
  'BLEND_DST_RGB:80c8 BLEND_SRC_RGB:80c9 BLEND_DST_ALPHA:80ca BLEND_SRC_ALPHA:80cb CONSTANT_COLOR:8001 ONE_MINUS_CONSTANT_COLOR:8002 ' +
  'CONSTANT_ALPHA:8003 ONE_MINUS_CONSTANT_ALPHA:8004 BLEND_COLOR:8005 ARRAY_BUFFER:8892 ELEMENT_ARRAY_BUFFER:8893 ' +
  'ARRAY_BUFFER_BINDING:8894 ELEMENT_ARRAY_BUFFER_BINDING:8895 STREAM_DRAW:88e0 STATIC_DRAW:88e4 DYNAMIC_DRAW:88e8 BUFFER_SIZE:8764 ' +
  'BUFFER_USAGE:8765 CURRENT_VERTEX_ATTRIB:8626 FRONT:404 BACK:405 FRONT_AND_BACK:408 TEXTURE_2D:de1 CULL_FACE:b44 BLEND:be2 ' +
  'DITHER:bd0 STENCIL_TEST:b90 DEPTH_TEST:b71 SCISSOR_TEST:c11 POLYGON_OFFSET_FILL:8037 SAMPLE_ALPHA_TO_COVERAGE:809e ' +
  'SAMPLE_COVERAGE:80a0 NO_ERROR:0 INVALID_ENUM:500 INVALID_VALUE:501 INVALID_OPERATION:502 OUT_OF_MEMORY:505 CW:900 CCW:901 ' +
  'LINE_WIDTH:b21 ALIASED_POINT_SIZE_RANGE:846d ALIASED_LINE_WIDTH_RANGE:846e CULL_FACE_MODE:b45 FRONT_FACE:b46 DEPTH_RANGE:b70 ' +
  'DEPTH_WRITEMASK:b72 DEPTH_CLEAR_VALUE:b73 DEPTH_FUNC:b74 STENCIL_CLEAR_VALUE:b91 STENCIL_FUNC:b92 STENCIL_FAIL:b94 ' +
  'STENCIL_PASS_DEPTH_FAIL:b95 STENCIL_PASS_DEPTH_PASS:b96 STENCIL_REF:b97 STENCIL_VALUE_MASK:b93 STENCIL_WRITEMASK:b98 ' +
  'STENCIL_BACK_FUNC:8800 STENCIL_BACK_FAIL:8801 STENCIL_BACK_PASS_DEPTH_FAIL:8802 STENCIL_BACK_PASS_DEPTH_PASS:8803 ' +
  'STENCIL_BACK_REF:8ca3 STENCIL_BACK_VALUE_MASK:8ca4 STENCIL_BACK_WRITEMASK:8ca5 VIEWPORT:ba2 SCISSOR_BOX:c10 ' +
  'COLOR_CLEAR_VALUE:c22 COLOR_WRITEMASK:c23 UNPACK_ALIGNMENT:cf5 PACK_ALIGNMENT:d05 MAX_TEXTURE_SIZE:d33 MAX_VIEWPORT_DIMS:d3a ' +
  'SUBPIXEL_BITS:d50 RED_BITS:d52 GREEN_BITS:d53 BLUE_BITS:d54 ALPHA_BITS:d55 DEPTH_BITS:d56 STENCIL_BITS:d57 ' +
  'POLYGON_OFFSET_UNITS:2a00 POLYGON_OFFSET_FACTOR:8038 TEXTURE_BINDING_2D:8069 SAMPLE_BUFFERS:80a8 SAMPLES:80a9 ' +
  'SAMPLE_COVERAGE_VALUE:80aa SAMPLE_COVERAGE_INVERT:80ab COMPRESSED_TEXTURE_FORMATS:86a3 DONT_CARE:1100 FASTEST:1101 NICEST:1102 ' +
  'GENERATE_MIPMAP_HINT:8192 BYTE:1400 UNSIGNED_BYTE:1401 SHORT:1402 UNSIGNED_SHORT:1403 INT:1404 UNSIGNED_INT:1405 FLOAT:1406 ' +
  'DEPTH_COMPONENT:1902 ALPHA:1906 RGB:1907 RGBA:1908 LUMINANCE:1909 LUMINANCE_ALPHA:190a UNSIGNED_SHORT_4_4_4_4:8033 ' +
  'UNSIGNED_SHORT_5_5_5_1:8034 UNSIGNED_SHORT_5_6_5:8363 FRAGMENT_SHADER:8b30 VERTEX_SHADER:8b31 MAX_VERTEX_ATTRIBS:8869 ' +
  'MAX_VERTEX_UNIFORM_VECTORS:8dfb MAX_VARYING_VECTORS:8dfc MAX_COMBINED_TEXTURE_IMAGE_UNITS:8b4d MAX_VERTEX_TEXTURE_IMAGE_UNITS:8b4c ' +
  'MAX_TEXTURE_IMAGE_UNITS:8872 MAX_FRAGMENT_UNIFORM_VECTORS:8dfd SHADER_TYPE:8b4f DELETE_STATUS:8b80 LINK_STATUS:8b82 ' +
  'VALIDATE_STATUS:8b83 ATTACHED_SHADERS:8b85 ACTIVE_UNIFORMS:8b86 ACTIVE_ATTRIBUTES:8b89 SHADING_LANGUAGE_VERSION:8b8c ' +
  'CURRENT_PROGRAM:8b8d NEVER:200 LESS:201 EQUAL:202 LEQUAL:203 GREATER:204 NOTEQUAL:205 GEQUAL:206 ALWAYS:207 KEEP:1e00 ' +
  'REPLACE:1e01 INCR:1e02 DECR:1e03 INVERT:150a INCR_WRAP:8507 DECR_WRAP:8508 VENDOR:1f00 RENDERER:1f01 VERSION:1f02 NEAREST:2600 ' +
  'LINEAR:2601 NEAREST_MIPMAP_NEAREST:2700 LINEAR_MIPMAP_NEAREST:2701 NEAREST_MIPMAP_LINEAR:2702 LINEAR_MIPMAP_LINEAR:2703 ' +
  'TEXTURE_MAG_FILTER:2800 TEXTURE_MIN_FILTER:2801 TEXTURE_WRAP_S:2802 TEXTURE_WRAP_T:2803 TEXTURE:1702 TEXTURE_CUBE_MAP:8513 ' +
  'TEXTURE_BINDING_CUBE_MAP:8514 TEXTURE_CUBE_MAP_POSITIVE_X:8515 TEXTURE_CUBE_MAP_NEGATIVE_X:8516 TEXTURE_CUBE_MAP_POSITIVE_Y:8517 ' +
  'TEXTURE_CUBE_MAP_NEGATIVE_Y:8518 TEXTURE_CUBE_MAP_POSITIVE_Z:8519 TEXTURE_CUBE_MAP_NEGATIVE_Z:851a MAX_CUBE_MAP_TEXTURE_SIZE:851c ' +
  'ACTIVE_TEXTURE:84e0 REPEAT:2901 CLAMP_TO_EDGE:812f MIRRORED_REPEAT:8370 FLOAT_VEC2:8b50 FLOAT_VEC3:8b51 FLOAT_VEC4:8b52 ' +
  'INT_VEC2:8b53 INT_VEC3:8b54 INT_VEC4:8b55 BOOL:8b56 BOOL_VEC2:8b57 BOOL_VEC3:8b58 BOOL_VEC4:8b59 FLOAT_MAT2:8b5a FLOAT_MAT3:8b5b ' +
  'FLOAT_MAT4:8b5c SAMPLER_2D:8b5e SAMPLER_CUBE:8b60 VERTEX_ATTRIB_ARRAY_ENABLED:8622 VERTEX_ATTRIB_ARRAY_SIZE:8623 ' +
  'VERTEX_ATTRIB_ARRAY_STRIDE:8624 VERTEX_ATTRIB_ARRAY_TYPE:8625 VERTEX_ATTRIB_ARRAY_NORMALIZED:886a VERTEX_ATTRIB_ARRAY_POINTER:8645 ' +
  'VERTEX_ATTRIB_ARRAY_BUFFER_BINDING:889f IMPLEMENTATION_COLOR_READ_TYPE:8b9a IMPLEMENTATION_COLOR_READ_FORMAT:8b9b ' +
  'COMPILE_STATUS:8b81 LOW_FLOAT:8df0 MEDIUM_FLOAT:8df1 HIGH_FLOAT:8df2 LOW_INT:8df3 MEDIUM_INT:8df4 HIGH_INT:8df5 FRAMEBUFFER:8d40 ' +
  'RENDERBUFFER:8d41 RGBA4:8056 RGB5_A1:8057 RGB565:8d62 DEPTH_COMPONENT16:81a5 STENCIL_INDEX8:8d48 DEPTH_STENCIL:84f9 ' +
  'RENDERBUFFER_WIDTH:8d42 RENDERBUFFER_HEIGHT:8d43 RENDERBUFFER_INTERNAL_FORMAT:8d44 RENDERBUFFER_RED_SIZE:8d50 ' +
  'RENDERBUFFER_GREEN_SIZE:8d51 RENDERBUFFER_BLUE_SIZE:8d52 RENDERBUFFER_ALPHA_SIZE:8d53 RENDERBUFFER_DEPTH_SIZE:8d54 ' +
  'RENDERBUFFER_STENCIL_SIZE:8d55 FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE:8cd0 FRAMEBUFFER_ATTACHMENT_OBJECT_NAME:8cd1 ' +
  'FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL:8cd2 FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE:8cd3 COLOR_ATTACHMENT0:8ce0 ' +
  'DEPTH_ATTACHMENT:8d00 STENCIL_ATTACHMENT:8d20 DEPTH_STENCIL_ATTACHMENT:821a NONE:0 FRAMEBUFFER_COMPLETE:8cd5 ' +
  'FRAMEBUFFER_INCOMPLETE_ATTACHMENT:8cd6 FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT:8cd7 FRAMEBUFFER_INCOMPLETE_DIMENSIONS:8cd9 ' +
  'FRAMEBUFFER_UNSUPPORTED:8cdd FRAMEBUFFER_BINDING:8ca6 RENDERBUFFER_BINDING:8ca7 MAX_RENDERBUFFER_SIZE:84e8 ' +
  'INVALID_FRAMEBUFFER_OPERATION:506 UNPACK_FLIP_Y_WEBGL:9240 UNPACK_PREMULTIPLY_ALPHA_WEBGL:9241 CONTEXT_LOST_WEBGL:9242 ' +
  'UNPACK_COLORSPACE_CONVERSION_WEBGL:9243 BROWSER_DEFAULT_WEBGL:9244').split(' ').forEach(function (pair) {
    var at = pair.indexOf(':');
    constants[pair.slice(0, at)] = parseInt(pair.slice(at + 1), 16);
  });
  var C = constants;

  function expose(name, type) {
    Object.defineProperty(type.prototype, Symbol.toStringTag, { configurable: true, value: name });
    Object.defineProperty(w, name, { configurable: true, writable: true, value: type });
    return type;
  }
  var types = {};
  ['Buffer', 'Texture', 'Framebuffer', 'Renderbuffer', 'Shader', 'Program', 'UniformLocation', 'ActiveInfo',
    'ShaderPrecisionFormat', 'VertexArrayObjectOES'].forEach(function (name) {
    var full = name === 'VertexArrayObjectOES' ? name : 'WebGL' + name;
    types[name] = expose(full, ({ [full]: class {} })[full]);
  });

  // The order of iron_gl::Kind.
  var KINDS = ['Buffer', 'Texture', 'Framebuffer', 'Renderbuffer', 'Shader', 'Shader', 'Program', 'VertexArrayObjectOES'];
  var EXTENSIONS = ['ANGLE_instanced_arrays', 'EXT_blend_minmax', 'OES_element_index_uint', 'OES_standard_derivatives',
    'OES_texture_float', 'OES_vertex_array_object'];
  var LIMITS = { 'd33': 4096, '851c': 4096, '84e8': 4096, '8869': 16, '8dfb': 256, '8dfc': 16, '8b4d': 32, '8b4c': 16, '8872': 16, '8dfd': 256,
    'd50': 8, '80a8': 0, '80a9': 0, '80aa': 1, '8b9a': 0x1401, '8b9b': 0x1908 };
  var limits = {};
  Object.keys(LIMITS).forEach(function (key) { limits[parseInt(key, 16)] = LIMITS[key]; });

  class WebGLRenderingContext {
    get canvas() { return this.$canvas; }
    get drawingBufferWidth() { this.$sync(); return this.$size[0]; }
    get drawingBufferHeight() { this.$sync(); return this.$size[1]; }
    // A canvas of another size gets a new drawing buffer.
    $sync() {
      var width = this.$canvas.width, height = this.$canvas.height;
      if (this.$width !== width || this.$height !== height) {
        this.$width = width; this.$height = height;
        this.$size = this.$do('resize', width, height);
      }
    }
    $do(op, a, b, c, d, e, f, g, h, i) { return call.call(this.$canvas, op, a, b, c, d, e, f, g, h, i); }
    $error(code) { this.$do('setError', code); }
    getContextAttributes() { return Object.assign({}, this.$attributes); }
    isContextLost() { return false; }
    getError() { return this.$do('getError'); }
    getSupportedExtensions() { return EXTENSIONS.slice(); }
    getExtension(name) {
      var found = EXTENSIONS.find(function (n) { return n.toLowerCase() === String(name).toLowerCase(); });
      if (!found) return null;
      if (this.$extensions[found]) return this.$extensions[found];
      this.$do('extension', found);
      var gl = this, out = {};
      if (found === 'ANGLE_instanced_arrays') {
        out = {
          VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE: 0x88fe,
          vertexAttribDivisorANGLE: function (index, divisor) { gl.$do('divisor', index, divisor); },
          drawArraysInstancedANGLE: function (mode, first, count, instances) { gl.$sync(); gl.$do('drawArrays', mode, first, count, instances); },
          drawElementsInstancedANGLE: function (mode, count, type, offset, instances) { gl.$sync(); gl.$do('drawElements', mode, count, type, offset, instances); }
        };
      } else if (found === 'EXT_blend_minmax') out = { MIN_EXT: 0x8007, MAX_EXT: 0x8008 };
      else if (found === 'OES_standard_derivatives') out = { FRAGMENT_SHADER_DERIVATIVE_HINT_OES: 0x8b8b };
      else if (found === 'OES_vertex_array_object') {
        out = {
          VERTEX_ARRAY_BINDING_OES: 0x85b5,
          createVertexArrayOES: function () { return gl.$create(7); },
          deleteVertexArrayOES: function (o) { gl.$delete(7, o); },
          isVertexArrayOES: function (o) { return gl.$is(7, o); },
          bindVertexArrayOES: function (o) { var id = gl.$id(o, 'VertexArrayObjectOES'); if (id >= 0) gl.$do('bindVertexArray', id); }
        };
      }
      return this.$extensions[found] = out;
    }

    // Objects.
    $create(kind) {
      var id = this.$do('create', kind);
      if (!id) return null;
      var object = Object.create(types[KINDS[kind]].prototype);
      object.$gl = this; object.$id = id;
      this.$objects[id] = object;
      return object;
    }
    // The number of an object of this context; 0 for null, -1 after an error.
    $id(object, name) {
      if (object === null || object === undefined) return 0;
      if (!(object instanceof types[name])) throw new TypeError('A ' + name + ' is required.');
      if (object.$gl !== this || object.$deleted) { this.$error(C.INVALID_OPERATION); return -1; }
      return object.$id;
    }
    $need(object, name) {
      var id = this.$id(object, name);
      if (id === 0) this.$error(C.INVALID_VALUE);
      return id > 0 ? id : 0;
    }
    $delete(kind, object) {
      if (!object || object.$deleted || object.$gl !== this) return;
      object.$deleted = true;
      this.$do('delete', kind, object.$id);
    }
    $is(kind, object) {
      return !!object && object.$gl === this && !object.$deleted && object instanceof types[KINDS[kind]] &&
        this.$do('is', kind, object.$id);
    }
    createBuffer() { return this.$create(0); }
    createTexture() { return this.$create(1); }
    createFramebuffer() { return this.$create(2); }
    createRenderbuffer() { return this.$create(3); }
    createShader(type) {
      if (type !== C.VERTEX_SHADER && type !== C.FRAGMENT_SHADER) { this.$error(C.INVALID_ENUM); return null; }
      return this.$create(type === C.VERTEX_SHADER ? 4 : 5);
    }
    createProgram() { return this.$create(6); }
    deleteBuffer(o) { this.$delete(0, o); }
    deleteTexture(o) { this.$delete(1, o); }
    deleteFramebuffer(o) { this.$delete(2, o); }
    deleteRenderbuffer(o) { this.$delete(3, o); }
    deleteShader(o) { this.$delete(4, o); }
    deleteProgram(o) { this.$delete(6, o); }
    isBuffer(o) { return this.$is(0, o); }
    isTexture(o) { return this.$is(1, o); }
    isFramebuffer(o) { return this.$is(2, o); }
    isRenderbuffer(o) { return this.$is(3, o); }
    isShader(o) { return this.$is(4, o); }
    isProgram(o) { return this.$is(6, o); }

    // Buffers and attributes.
    bindBuffer(target, buffer) { var id = this.$id(buffer, 'Buffer'); if (id >= 0) this.$do('bindBuffer', target, id); }
    bufferData(target, data, usage) {
      if (data === null || data === undefined) return this.$error(C.INVALID_VALUE);
      this.$do('bufferData', target, data, usage);
    }
    bufferSubData(target, offset, data) {
      if (data === null || data === undefined) return this.$error(C.INVALID_VALUE);
      this.$do('bufferSubData', target, offset, data);
    }
    getBufferParameter(target, name) { return this.$do('getBufferParameter', target, name); }
    vertexAttribPointer(index, size, type, normalized, stride, offset) {
      this.$do('pointer', index, size, type, !!normalized, stride, offset);
    }
    enableVertexAttribArray(index) { this.$do('enableArray', index, true); }
    disableVertexAttribArray(index) { this.$do('enableArray', index, false); }
    vertexAttrib1f(i, x) { this.$do('attrib', i, x, 0, 0, 1); }
    vertexAttrib2f(i, x, y) { this.$do('attrib', i, x, y, 0, 1); }
    vertexAttrib3f(i, x, y, z) { this.$do('attrib', i, x, y, z, 1); }
    vertexAttrib4f(i, x, y, z, v) { this.$do('attrib', i, x, y, z, v); }
    vertexAttrib1fv(i, v) { this.$do('attrib', i, v[0], 0, 0, 1); }
    vertexAttrib2fv(i, v) { this.$do('attrib', i, v[0], v[1], 0, 1); }
    vertexAttrib3fv(i, v) { this.$do('attrib', i, v[0], v[1], v[2], 1); }
    vertexAttrib4fv(i, v) { this.$do('attrib', i, v[0], v[1], v[2], v[3]); }
    getVertexAttrib(index, name) {
      var s = this.$do('attribState', index);
      if (!s) return null;
      switch (name) {
        case C.VERTEX_ATTRIB_ARRAY_ENABLED: return !!s[0];
        case C.VERTEX_ATTRIB_ARRAY_SIZE: return s[1];
        case C.VERTEX_ATTRIB_ARRAY_STRIDE: return s[2];
        case C.VERTEX_ATTRIB_ARRAY_TYPE: return s[3];
        case C.VERTEX_ATTRIB_ARRAY_NORMALIZED: return !!s[4];
        case C.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING: return this.$objects[s[5]] || null;
        case 0x88fe: return s[7];
        case C.CURRENT_VERTEX_ATTRIB: return new Float32Array(s.slice(8));
      }
      this.$error(C.INVALID_ENUM);
      return null;
    }
    getVertexAttribOffset(index) { var s = this.$do('attribState', index); return s ? s[6] : 0; }
    drawArrays(mode, first, count) { this.$sync(); this.$do('drawArrays', mode, first, count, 1); }
    drawElements(mode, count, type, offset) { this.$sync(); this.$do('drawElements', mode, count, type, offset, 1); }

    // Shaders and programs.
    shaderSource(shader, source) { var id = this.$need(shader, 'Shader'); if (id) this.$do('shaderSource', id, String(source)); }
    getShaderSource(shader) { var id = this.$need(shader, 'Shader'); return id ? this.$do('getShaderSource', id) : null; }
    compileShader(shader) { var id = this.$need(shader, 'Shader'); if (id) this.$do('compile', id); }
    getShaderInfoLog(shader) { var id = this.$need(shader, 'Shader'); return id ? this.$do('shaderLog', id) : null; }
    getShaderParameter(shader, name) {
      var id = this.$need(shader, 'Shader'), v = id ? this.$do('shaderParameter', id, name) : null;
      return v !== null && name !== C.SHADER_TYPE ? !!v : v;
    }
    getShaderPrecisionFormat(shader, precision) {
      var out = Object.create(types.ShaderPrecisionFormat.prototype);
      var whole = precision >= C.LOW_INT;
      out.rangeMin = whole ? 24 : 127; out.rangeMax = whole ? 24 : 127; out.precision = whole ? 0 : 23;
      return out;
    }
    attachShader(program, shader) { this.$attach(program, shader, true); }
    detachShader(program, shader) { this.$attach(program, shader, false); }
    $attach(program, shader, on) {
      var p = this.$need(program, 'Program'), s = this.$need(shader, 'Shader');
      if (p && s) this.$do('attach', p, s, on);
    }
    getAttachedShaders(program) {
      var p = this.$need(program, 'Program'), objects = this.$objects;
      return p ? this.$do('attached', p).map(function (id) { return objects[id]; }) : null;
    }
    bindAttribLocation(program, index, name) { var p = this.$need(program, 'Program'); if (p) this.$do('bindAttrib', p, index, String(name)); }
    linkProgram(program) {
      var p = this.$need(program, 'Program');
      if (p) { program.$link = (program.$link || 0) + 1; this.$do('link', p); }
    }
    validateProgram(program) { var p = this.$need(program, 'Program'); if (p) this.$do('validate', p); }
    useProgram(program) { var id = this.$id(program, 'Program'); if (id >= 0) this.$do('useProgram', id); }
    getProgramInfoLog(program) { var p = this.$need(program, 'Program'); return p ? this.$do('programLog', p) : null; }
    getProgramParameter(program, name) {
      var p = this.$need(program, 'Program'), v = p ? this.$do('programParameter', p, name) : null;
      return v !== null && (name === C.DELETE_STATUS || name === C.LINK_STATUS || name === C.VALIDATE_STATUS) ? !!v : v;
    }
    $active(op, program, index) {
      var p = this.$need(program, 'Program'), found = p ? this.$do(op, p, index) : null;
      if (!found) return null;
      var out = Object.create(types.ActiveInfo.prototype);
      out.name = found[0]; out.type = found[1]; out.size = found[2];
      return out;
    }
    getActiveUniform(program, index) { return this.$active('activeUniform', program, index); }
    getActiveAttrib(program, index) { return this.$active('activeAttrib', program, index); }
    getAttribLocation(program, name) { var p = this.$need(program, 'Program'); return p ? this.$do('attribLocation', p, String(name)) : -1; }
    getUniformLocation(program, name) {
      var p = this.$need(program, 'Program'), at = p ? this.$do('uniformLocation', p, String(name)) : null;
      if (at === null) return null;
      var out = Object.create(types.UniformLocation.prototype);
      out.$program = program; out.$link = program.$link; out.$at = at;
      return out;
    }
    $location(location) {
      if (location === null || location === undefined) return null;
      if (!(location instanceof types.UniformLocation)) throw new TypeError('A WebGLUniformLocation is required.');
      var p = location.$program;
      if (p.$gl !== this || location.$link !== p.$link) { this.$error(C.INVALID_OPERATION); return null; }
      return location;
    }
    getUniform(program, location) {
      if (!this.$location(location) || location.$program !== program) return null;
      var found = this.$do('getUniform', program.$id, location.$at);
      if (!found) return null;
      var type = found[0], values = found.slice(1);
      if (type >= C.BOOL && type <= C.BOOL_VEC4) return type === C.BOOL ? !!values[0] : values.map(Boolean);
      if (values.length === 1) return values[0];
      return type >= C.INT_VEC2 && type <= C.INT_VEC4 ? new Int32Array(values) : new Float32Array(values);
    }
    $uniform(location, size, integers, matrix, data) {
      if (!this.$location(location)) return;
      if (!(data instanceof Float32Array)) {
        if (!data || typeof data.length !== 'number') throw new TypeError('An array is required.');
        data = new Float32Array(data);
      }
      this.$do('uniform', location.$program.$id, location.$at, size, integers, matrix, data);
    }
    $matrix(location, size, transpose, data) {
      if (transpose) return this.$error(C.INVALID_VALUE);
      this.$uniform(location, size, false, true, data);
    }

    // Textures.
    activeTexture(unit) { this.$do('activeTexture', unit); }
    bindTexture(target, texture) { var id = this.$id(texture, 'Texture'); if (id >= 0) this.$do('bindTexture', target, id); }
    $pixels(type, pixels) {
      var right = type === C.UNSIGNED_BYTE ? pixels instanceof Uint8Array || pixels instanceof Uint8ClampedArray
        : type === C.FLOAT ? pixels instanceof Float32Array : pixels instanceof Uint16Array;
      if (!right) this.$error(C.INVALID_OPERATION);
      return right;
    }
    // ImageData, an image or a canvas; `a` and `b` are the format or the offset.
    $source(sub, target, level, a, b, format, type, source) {
      if (source instanceof w.HTMLImageElement || source instanceof w.HTMLCanvasElement) {
        if (this.$do('texElement', source, [sub, target, level, a, b, format, type].join(' ')) === false) {
          throw new w.DOMException('The image cannot be used as a texture.', 'SecurityError');
        }
        return;
      }
      if (!source || !source.data || !source.width) throw new TypeError('Not an image source.');
      this.$do('texData', source.data, [sub, target, level, a, b, format, type, source.width, source.height].join(' '));
    }
    texImage2D(target, level, internal, width, height, border, format, type, pixels) {
      if (arguments.length <= 6) return this.$source(0, target, level, internal, 0, width, height, border);
      if (border !== 0) return this.$error(C.INVALID_VALUE);
      if (pixels !== null && pixels !== undefined && !this.$pixels(type, pixels)) return;
      this.$do('texImage', target, level, internal, width, height, format, type, pixels || null);
    }
    texSubImage2D(target, level, x, y, width, height, format, type, pixels) {
      if (arguments.length <= 7) return this.$source(1, target, level, x, y, width, height, format);
      if (!this.$pixels(type, pixels)) return;
      this.$do('texSubImage', target, level, x, y, width, height, format, type, pixels);
    }
    compressedTexImage2D() { this.$error(C.INVALID_ENUM); }
    compressedTexSubImage2D() { this.$error(C.INVALID_ENUM); }
    copyTexImage2D(target, level, format, x, y, width, height, border) {
      if (border !== 0) return this.$error(C.INVALID_VALUE);
      this.$sync();
      this.$do('copyTex', [target, level, format, 0, 0, x, y, width, height].join(' '));
    }
    copyTexSubImage2D(target, level, dx, dy, x, y, width, height) {
      this.$sync();
      this.$do('copyTex', [target, level, 0, dx, dy, x, y, width, height].join(' '));
    }
    texParameteri(target, name, value) { this.$do('texParameter', target, name, value); }
    texParameterf(target, name, value) { this.$do('texParameter', target, name, value); }
    getTexParameter(target, name) { return this.$do('getTexParameter', target, name); }
    generateMipmap(target) { this.$do('mipmap', target); }
    pixelStorei(name, value) { this.$do('pixelStore', name, Number(value)); }

    // Framebuffers.
    bindFramebuffer(target, o) { var id = this.$id(o, 'Framebuffer'); if (id >= 0) this.$do('bindFramebuffer', target, id); }
    bindRenderbuffer(target, o) { var id = this.$id(o, 'Renderbuffer'); if (id >= 0) this.$do('bindRenderbuffer', target, id); }
    renderbufferStorage(target, format, width, height) { this.$do('storage', target, format, width, height); }
    getRenderbufferParameter(target, name) { return this.$do('renderbufferParameter', name); }
    framebufferTexture2D(target, point, textureTarget, texture, level) {
      var id = this.$id(texture, 'Texture');
      if (target !== C.FRAMEBUFFER) return this.$error(C.INVALID_ENUM);
      if (id >= 0) this.$do('framebufferTexture', point, textureTarget, id, level);
    }
    framebufferRenderbuffer(target, point, renderTarget, renderbuffer) {
      var id = this.$id(renderbuffer, 'Renderbuffer');
      if (target !== C.FRAMEBUFFER || renderTarget !== C.RENDERBUFFER) return this.$error(C.INVALID_ENUM);
      if (id >= 0) this.$do('framebufferRenderbuffer', point, id);
    }
    getFramebufferAttachmentParameter(target, point, name) {
      var found = this.$do('attachment', point);
      if (!found) { this.$error(C.INVALID_OPERATION); return null; }
      if (name === C.FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE) return found[0];
      if (name === C.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME) return this.$objects[found[1]] || null;
      return 0;
    }
    checkFramebufferStatus(target) {
      if (target !== C.FRAMEBUFFER) { this.$error(C.INVALID_ENUM); return 0; }
      return this.$do('status');
    }
    readPixels(x, y, width, height, format, type, pixels) {
      if (format !== C.RGBA || type !== C.UNSIGNED_BYTE) return this.$error(C.INVALID_OPERATION);
      if (!this.$pixels(type, pixels)) return;
      this.$sync();
      this.$do('readPixels', x, y, width, height, pixels);
    }

    // Fixed-function state.
    clear(mask) { this.$sync(); this.$do('clear', mask); }
    clearColor(r, g, b, a) { this.$do('clearColor', r, g, b, a); }
    clearDepth(v) { this.$do('clearDepth', v); }
    clearStencil(v) { this.$do('clearStencil', v); }
    colorMask(r, g, b, a) { this.$do('colorMask', !!r, !!g, !!b, !!a); }
    depthMask(on) { this.$do('depthMask', !!on); }
    depthFunc(f) { this.$do('depthFunc', f); }
    depthRange(near, far) { if (near > far) return this.$error(C.INVALID_OPERATION); this.$do('depthRange', near, far); }
    enable(cap) { this.$do('enable', cap, true); }
    disable(cap) { this.$do('enable', cap, false); }
    isEnabled(cap) { return this.$do('isEnabled', cap); }
    viewport(x, y, width, height) { this.$sync(); this.$do('viewport', x, y, width, height); }
    scissor(x, y, width, height) { this.$do('scissor', x, y, width, height); }
    cullFace(face) { this.$do('cullFace', face); }
    frontFace(mode) { this.$do('frontFace', mode); }
    lineWidth(width) { this.$do('lineWidth', width); }
    polygonOffset(factor, units) { this.$do('polygonOffset', factor, units); }
    stencilFunc(func, ref, mask) { this.$do('stencilFunc', C.FRONT_AND_BACK, func, ref, mask >>> 0); }
    stencilFuncSeparate(face, func, ref, mask) { this.$do('stencilFunc', face, func, ref, mask >>> 0); }
    stencilOp(fail, zfail, zpass) { this.$do('stencilOp', C.FRONT_AND_BACK, fail, zfail, zpass); }
    stencilOpSeparate(face, fail, zfail, zpass) { this.$do('stencilOp', face, fail, zfail, zpass); }
    stencilMask(mask) { this.$do('stencilMask', C.FRONT_AND_BACK, mask >>> 0); }
    stencilMaskSeparate(face, mask) { this.$do('stencilMask', face, mask >>> 0); }
    blendColor(r, g, b, a) { this.$do('blendColor', r, g, b, a); }
    blendEquation(mode) { this.$do('blendEquation', mode, mode); }
    blendEquationSeparate(rgb, alpha) { this.$do('blendEquation', rgb, alpha); }
    blendFunc(src, dst) { this.$do('blendFunc', src, dst, src, dst); }
    blendFuncSeparate(a, b, c, d) { this.$do('blendFunc', a, b, c, d); }
    sampleCoverage() {}
    hint() {}
    finish() {}
    flush() {}

    getParameter(name) {
      if (name in limits) return limits[name];
      var attributes = this.$attributes;
      switch (name) {
        case C.VERSION: return 'WebGL 1.0';
        case C.SHADING_LANGUAGE_VERSION: return 'WebGL GLSL ES 1.0';
        case C.VENDOR: return 'IRON';
        case C.RENDERER: return 'IRON software renderer';
        case C.MAX_VIEWPORT_DIMS: return new Int32Array([4096, 4096]);
        case C.ALIASED_POINT_SIZE_RANGE: return new Float32Array([1, 1024]);
        case C.ALIASED_LINE_WIDTH_RANGE: return new Float32Array([1, 32]);
        case C.COMPRESSED_TEXTURE_FORMATS: return new Uint32Array(0);
        case C.RED_BITS: case C.GREEN_BITS: case C.BLUE_BITS: return 8;
        case C.ALPHA_BITS: return attributes.alpha ? 8 : 0;
        case C.DEPTH_BITS: return attributes.depth ? 24 : 0;
        case C.STENCIL_BITS: return attributes.stencil ? 8 : 0;
        case C.SAMPLE_COVERAGE_INVERT: return false;
        case C.GENERATE_MIPMAP_HINT: return C.DONT_CARE;
        case C.UNPACK_COLORSPACE_CONVERSION_WEBGL: return C.BROWSER_DEFAULT_WEBGL;
      }
      var v = this.$do('parameter', name);
      if (!v) { this.$error(C.INVALID_ENUM); return null; }
      switch (name) {
        case C.VIEWPORT: case C.SCISSOR_BOX: return new Int32Array(v);
        case C.COLOR_CLEAR_VALUE: case C.BLEND_COLOR: case C.DEPTH_RANGE: return new Float32Array(v);
        case C.COLOR_WRITEMASK: return v.map(Boolean);
        case C.DEPTH_WRITEMASK: case C.UNPACK_FLIP_Y_WEBGL: case C.UNPACK_PREMULTIPLY_ALPHA_WEBGL: return !!v[0];
        case C.ARRAY_BUFFER_BINDING: case C.ELEMENT_ARRAY_BUFFER_BINDING: case C.FRAMEBUFFER_BINDING:
        case C.RENDERBUFFER_BINDING: case C.CURRENT_PROGRAM: case C.TEXTURE_BINDING_2D: case C.TEXTURE_BINDING_CUBE_MAP:
        case 0x85b5: return this.$objects[v[0]] || null;
      }
      return v[0];
    }
  }
  var proto = WebGLRenderingContext.prototype;
  // Capabilities read as parameters too.
  var getParameter = proto.getParameter, capabilities = [C.BLEND, C.CULL_FACE, C.DEPTH_TEST, C.DITHER,
    C.POLYGON_OFFSET_FILL, C.SCISSOR_TEST, C.STENCIL_TEST, C.SAMPLE_ALPHA_TO_COVERAGE, C.SAMPLE_COVERAGE];
  proto.getParameter = function (name) {
    return capabilities.indexOf(name) >= 0 ? this.isEnabled(name) : getParameter.call(this, name);
  };
  [1, 2, 3, 4].forEach(function (n) {
    ['f', 'i'].forEach(function (kind) {
      var integers = kind === 'i';
      proto['uniform' + n + kind] = function (location, x, y, z, v) {
        this.$uniform(location, n, integers, false, [x, y, z, v].slice(0, n));
      };
      proto['uniform' + n + kind + 'v'] = function (location, data) { this.$uniform(location, n, integers, false, data); };
    });
  });
  [2, 3, 4].forEach(function (n) {
    proto['uniformMatrix' + n + 'fv'] = function (location, transpose, data) { this.$matrix(location, n * n, transpose, data); };
  });
  Object.keys(C).forEach(function (name) {
    var descriptor = { enumerable: true, value: C[name] };
    Object.defineProperty(WebGLRenderingContext, name, descriptor);
    Object.defineProperty(proto, name, descriptor);
  });
  expose('WebGLRenderingContext', WebGLRenderingContext);

  return function (canvas, asked) {
    asked = asked || {};
    // Everything is drawn in software.
    if (asked.failIfMajorPerformanceCaveat) return null;
    var flag = function (name, fallback) { return asked[name] === undefined ? fallback : !!asked[name]; };
    var attributes = {
      alpha: flag('alpha', true), antialias: false, depth: flag('depth', true), desynchronized: false,
      failIfMajorPerformanceCaveat: false, powerPreference: 'default', premultipliedAlpha: flag('premultipliedAlpha', true),
      preserveDrawingBuffer: flag('preserveDrawingBuffer', false), stencil: flag('stencil', false)
    };
    var width = canvas.width, height = canvas.height;
    var size = call.call(canvas, 'open', width, height, attributes.alpha, attributes.depth, attributes.stencil,
      attributes.premultipliedAlpha, attributes.preserveDrawingBuffer);
    if (!size) return null;
    var gl = Object.create(proto);
    gl.$canvas = canvas; gl.$attributes = attributes; gl.$objects = {}; gl.$extensions = {};
    gl.$width = width; gl.$height = height; gl.$size = size;
    return gl;
  };
})
