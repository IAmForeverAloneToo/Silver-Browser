//! The crate's shaders: what compiles and what does not, in the
//! reference's words; programs that link, their WGSL validated by naga;
//! their attributes, uniforms and blocks where they are.

use crate::{LinkOptions, Options, Program, Stage, compile, link};

fn webgl1() -> Options {
    Options::default()
}

fn webgl2() -> Options {
    Options {
        webgl2: true,
        ..Options::default()
    }
}

/// The info log of a shader that does not compile.
fn error(source: &str, stage: Stage, options: &Options) -> String {
    match compile(source, stage, options) {
        Ok(_) => panic!("compiled: {source}"),
        Err(log) => log,
    }
}

/// The program of two shaders that compile and link.
fn program(vs: &str, fs: &str, options: &Options) -> Program {
    let v = compile(vs, Stage::Vertex, options).unwrap_or_else(|log| panic!("vertex: {log}"));
    let f = compile(fs, Stage::Fragment, options).unwrap_or_else(|log| panic!("fragment: {log}"));
    link(&v, &f, &LinkOptions::default()).unwrap_or_else(|log| panic!("link: {log}"))
}

const TRIANGLE_VS: &str = "attribute vec4 a_position;\n\
    attribute vec2 a_uv;\n\
    uniform mat4 u_matrix;\n\
    varying vec2 v_uv;\n\
    void main() {\n\
      v_uv = a_uv;\n\
      gl_Position = u_matrix * a_position;\n\
    }\n";

const TRIANGLE_FS: &str = "precision mediump float;\n\
    uniform sampler2D u_texture;\n\
    uniform vec4 u_tint;\n\
    varying vec2 v_uv;\n\
    void main() {\n\
      gl_FragColor = texture2D(u_texture, v_uv) * u_tint;\n\
    }\n";

#[test]
fn a_textured_triangle_links_with_its_attributes_uniforms_and_sampler() {
    let p = program(TRIANGLE_VS, TRIANGLE_FS, &webgl1());
    let names: Vec<(&str, u32, u32)> = p
        .attributes
        .iter()
        .map(|a| (a.name.as_str(), a.location, a.gl_type))
        .collect();
    assert_eq!(names, [("a_position", 0, 0x8B52), ("a_uv", 1, 0x8B50)]);
    let uniforms: Vec<(&str, u32, u32)> = p
        .uniforms
        .iter()
        .map(|u| (u.name.as_str(), u.gl_type, u.offset))
        .collect();
    // After the translation's own 32 bytes.
    assert_eq!(uniforms, [("u_matrix", 0x8B5C, 32), ("u_tint", 0x8B52, 96)]);
    assert_eq!(p.samplers.len(), 1);
    assert_eq!(
        (
            p.samplers[0].name.as_str(),
            p.samplers[0].gl_type,
            p.samplers[0].bindings.clone()
        ),
        ("u_texture", 0x8B5E, vec![1])
    );
    assert_eq!(p.uniform_size, 112);
    assert!(p.points.is_none());
    assert_eq!(p.outputs.len(), 1);
}

#[test]
fn errors_are_said_as_the_reference_says_them() {
    let fs = "precision mediump float;\nvoid main() { gl_FragColor = vec4(undefinedThing); }\n";
    assert_eq!(
        error(fs, Stage::Fragment, &webgl1()),
        "ERROR: 0:2: 'undefinedThing' : undeclared identifier\n"
    );
    // A block's member of type void, as a struct's (glsl_parse found it
    // made WGSL of no type).
    assert_eq!(
        error(
            "#version 300 es\nuniform Material { void tint; bool lit; };\nvoid main() {}\n",
            Stage::Vertex,
            &webgl2()
        ),
        "ERROR: 0:2: 'void' : illegal use of type 'void'\n"
    );
    // An array of void, at the top level and in a function (glsl_parse
    // found it made WGSL of no type).
    for (source, line) in [
        (
            "void m[2];
void main() {}
",
            2,
        ),
        (
            "void main() {
void m[2];
}
",
            3,
        ),
    ] {
        assert_eq!(
            error(
                &format!(
                    "#version 300 es
{source}"
                ),
                Stage::Vertex,
                &webgl2()
            ),
            format!(
                "ERROR: 0:{line}: 'm' : illegal use of type 'void'
"
            )
        );
    }
    // A block with no member, as a struct with no field (glsl_parse found
    // it made WGSL of an empty struct).
    assert_eq!(
        error(
            "#version 300 es\nuniform Material { };\nvoid main() {}\n",
            Stage::Vertex,
            &webgl2()
        ),
        "ERROR: 0:2: '}' : syntax error\n"
    );
    // A `#line` past any line's number is held to u32's, not overflowed
    // (glsl_parse found it).
    assert_eq!(
        error(
            "#line 9223372036854775807\n#line 9223372036854775807\nvoid main() { x }\n",
            Stage::Vertex,
            &webgl1()
        ),
        "ERROR: 0:4294967295: 'x' : undeclared identifier\n"
    );
    // An expression of more binary operators than MAX_GLSL_OPERATORS is
    // refused (the Khronos suite's long expressions overflowed the
    // stack); as many in statements of their own are not.
    let sum = |n: usize| vec!["x"; n + 1].join(" + ");
    let long = format!(
        "void main() {{ float x = 1.0; x = {}; gl_Position = vec4(x); }}",
        sum(crate::MAX_GLSL_OPERATORS + 1)
    );
    assert!(error(&long, Stage::Vertex, &webgl1()).contains("Expression too complex"));
    let statements = format!(
        "void main() {{ float x = 1.0; x = {0}; x = {0}; gl_Position = vec4(x); }}",
        sum(crate::MAX_GLSL_OPERATORS / 2 + 10)
    );
    compile(&statements, Stage::Vertex, &webgl1()).unwrap();
    // No default precision: a float of the shader's own is refused, the
    // built-ins' are not.
    compile(
        "void main() { gl_FragColor = vec4(1.0); }",
        Stage::Fragment,
        &webgl1(),
    )
    .unwrap();
    assert_eq!(
        error(
            "void main() { float x = 1.0; gl_FragColor = vec4(x); }",
            Stage::Fragment,
            &webgl1()
        ),
        "ERROR: 0:1: '' : No precision specified for (float)\n"
    );
    assert!(error("void f() {}", Stage::Vertex, &webgl1()).contains("Missing main()"));
    assert!(
        error("void main() { int x = 1.0; }", Stage::Vertex, &webgl1())
            .contains("cannot convert from 'float' to 'int'")
    );
    assert!(
        error(
            "void main() { vec3 v = vec3(1.0) + vec2(1.0); }",
            Stage::Vertex,
            &webgl1()
        )
        .contains("wrong operand types")
    );
    assert!(
        error("void webgl_f() {} void main() {}", Stage::Vertex, &webgl1())
            .contains("reserved built-in name")
    );
    assert!(
        error("void main() { while (true) {} }", Stage::Vertex, &webgl1())
            .contains("This type of loop is not allowed")
    );
    assert!(
        error("void f(); void main() { f(); }", Stage::Vertex, &webgl1())
            .contains("Function declared but not defined")
    );
    assert!(
        error(
            "void f() { f(); } void main() { f(); }",
            Stage::Vertex,
            &webgl1()
        )
        .contains("Function recursion detected")
    );
    assert!(
        error(
            "#extension GL_FOO : require\nvoid main() {}",
            Stage::Vertex,
            &webgl1()
        )
        .contains("extension is not supported")
    );
    assert!(
        error("#version 300 es\nvoid main() {}", Stage::Vertex, &webgl1())
            .contains("unsupported shader version")
    );
    assert!(
        error(
            "void main() { float a[2]; a[2] = 1.0; }",
            Stage::Vertex,
            &webgl1()
        )
        .contains("array index out of range")
    );
    assert!(
        error("void main() { int a = 1 / 0; }", Stage::Vertex, &webgl1())
            .contains("Divide by zero")
    );
    assert!(
        error(
            "void main() { gl_Position = vec4(1.0) $ }",
            Stage::Vertex,
            &webgl1()
        )
        .contains("invalid character")
    );
}

#[test]
fn appendix_a_holds_loops_to_their_form() {
    let ok = "void main() { float s = 0.0; for (int i = 0; i < 4; i++) { s += float(i); } gl_Position = vec4(s); }";
    compile(ok, Stage::Vertex, &webgl1()).unwrap();
    for bad in [
        "void main() { int n = 4; for (int i = 0; i < n; i++) {} }",
        "void main() { for (int i = 0; i < 4; i++) { i = 2; } }",
        "void main() { int i; for (i = 0; i < 4; i++) {} }",
        "void main() { for (int i = 0; i < 4; i *= 2) {} }",
    ] {
        assert!(compile(bad, Stage::Vertex, &webgl1()).is_err(), "{bad}");
    }
}

#[test]
fn the_preprocessor_expands_macros_and_takes_conditionals() {
    let fs = "#define COLOR(r, g) vec4(r, g, 0.0, 1.0)\n\
        #define ONE 1\n\
        #if defined(ONE) && ONE > 0 && GL_ES\n\
        precision highp float;\n\
        #else\n\
        this is not compiled\n\
        #endif\n\
        #ifdef GL_FRAGMENT_PRECISION_HIGH\n\
        void main() { gl_FragColor = COLOR(1.0, float(__LINE__)); }\n\
        #endif\n";
    program(TRIANGLE_VS, fs, &webgl1());
    assert!(
        error(
            "#if UNDEFINED\n#endif\nvoid main() {}",
            Stage::Vertex,
            &webgl1()
        )
        .contains("unexpected token")
    );
    assert!(error("#define GL_X 1\nvoid main() {}", Stage::Vertex, &webgl1()).contains("reserved"));
    assert!(
        error("#error stop here\nvoid main() {}", Stage::Vertex, &webgl1())
            .contains("'#error' : stop here")
    );
    assert!(
        error("#if 1\nvoid main() {}", Stage::Vertex, &webgl1()).contains("unexpected end of file")
    );
}

#[test]
fn the_language_translates_and_validates() {
    let vs = "attribute vec3 a_p;\n\
        uniform float u_values[4];\n\
        uniform bool u_flag;\n\
        uniform mat2 u_m2;\n\
        struct Light { vec3 color; float power; };\n\
        uniform Light u_light;\n\
        uniform Light u_lights[2];\n\
        varying vec3 v_color;\n\
        varying mat2 v_m;\n\
        float counter;\n\
        void bump(inout float x, out float y) { x += 1.0; y = x * 2.0; }\n\
        vec3 shade(Light l) { return l.color * l.power; }\n\
        void main() {\n\
          float a = 0.0;\n\
          for (int i = 0; i < 4; i++) { a += u_values[i]; }\n\
          float b;\n\
          bump(a, b);\n\
          vec4 v = vec4(a, b, 0.0, 1.0);\n\
          v.zx = vec2(3.0, 4.0);\n\
          v.y += v.x++ * --counter;\n\
          bool t = u_flag && (counter++ > 0.0);\n\
          v.w = t ? 1.0 : (counter = 2.0);\n\
          mat3 m = mat3(1.0);\n\
          mat2 n = mat2(m);\n\
          n = n * u_m2 + mat2(v.xy, v.zw) / 2.0;\n\
          v_m = n;\n\
          v_color = shade(u_light) + shade(u_lights[1]) + vec3(mod(a, 2.0), mod(v.xy, 3.0));\n\
          gl_Position = vec4(a_p, 1.0) + v;\n\
          gl_PointSize = 4.0;\n\
        }\n";
    let fs = "precision mediump float;\n\
        varying vec3 v_color;\n\
        varying mat2 v_m;\n\
        uniform samplerCube u_cube;\n\
        uniform sampler2D u_maps[2];\n\
        void main() {\n\
          vec4 c = textureCube(u_cube, v_color);\n\
          for (int i = 0; i < 2; i++) { c += texture2D(u_maps[i], v_m[0]); }\n\
          if (c.a < 0.5) discard;\n\
          gl_FragColor = vec4(v_color, 1.0) * c + vec4(gl_FragCoord.xy, gl_PointCoord) * (gl_FrontFacing ? 1.0 : 0.0);\n\
        }\n";
    let p = program(vs, fs, &webgl1());
    assert!(
        p.points.is_some(),
        "a vertex shader writing gl_PointSize has a points variant"
    );
    let find = |name: &str| {
        p.uniforms
            .iter()
            .find(|u| u.name == name)
            .unwrap_or_else(|| panic!("{name}: {:?}", p.uniforms))
            .clone()
    };
    // An array of floats, each in a vec4.
    let values = find("u_values[0]");
    assert_eq!((values.size, values.array_stride), (4, 16));
    assert_eq!(find("u_flag").gl_type, 0x8B56);
    assert_eq!(find("u_m2").matrix_stride, 16);
    // A struct of a vec3 and a float is 16 bytes, as std140 has it.
    assert_eq!(
        find("u_lights[1].power").offset,
        find("u_lights[0].power").offset + 16
    );
    assert_eq!(
        find("u_light.power").offset,
        find("u_light.color").offset + 12
    );
    let maps = p
        .samplers
        .iter()
        .find(|s| s.name == "u_maps[0]")
        .expect("the array");
    assert_eq!(maps.size, 2);
}

#[test]
fn glsl_es_3_00_translates_its_own() {
    let vs = "#version 300 es\n\
        layout(location = 2) in vec4 a_position;\n\
        in uvec2 a_ids;\n\
        flat out uint v_id;\n\
        out vec2 v_uv[2];\n\
        layout(std140) uniform Scene { mat4 view; vec3 sun; float time; mat2 small; float list[3]; } scene;\n\
        uniform Material { vec4 tint; bool lit; };\n\
        void main() {\n\
          v_id = -a_ids.x ^ ((-a_ids).y << 2u) ^ (a_ids.y << 50u) ^ (a_ids >> uvec2(33u, 1u)).x;\n\
          v_uv[0] = a_position.xy;\n\
          v_uv[1] = vec2(float(gl_VertexID), float(gl_InstanceID)) * scene.list[1];\n\
          gl_Position = scene.view * a_position + vec4(scene.sun * scene.time, 0.0) + tint * (lit ? 1.0 : 0.0);\n\
          gl_Position.xy = scene.small * gl_Position.xy;\n\
        }\n";
    let fs = "#version 300 es\n\
        precision highp float;\n\
        precision highp isampler2D;\n\
        precision highp sampler2DArray;\n\
        precision highp sampler2DShadow;\n\
        flat in uint v_id;\n\
        in vec2 v_uv[2];\n\
        uniform isampler2D u_ints;\n\
        uniform sampler2DArray u_layers;\n\
        uniform sampler2DShadow u_shadow;\n\
        layout(location = 0) out vec4 color;\n\
        layout(location = 1) out ivec4 ids;\n\
        int pick(uint id) {\n\
          switch (int(id % 4u)) {\n\
            case 0: return 1;\n\
            case 1:\n\
            case 2: { int k = 2; k += 1; return k; }\n\
            default: break;\n\
          }\n\
          int n = 0;\n\
          switch (int(id)) { case 5: n = 1; case 6: n += 2; break; default: n = 7; }\n\
          return n;\n\
        }\n\
        void main() {\n\
          ivec2 size = textureSize(u_ints, 0);\n\
          ids = texelFetch(u_ints, ivec2(v_uv[0]) % size, 0) + ivec4(pick(v_id));\n\
          color = texture(u_layers, vec3(v_uv[1], 1.0)) * texture(u_shadow, vec3(v_uv[0], 0.5));\n\
          color += textureLod(u_layers, vec3(v_uv[0], 0.0), 1.0) + vec4(uintBitsToFloat(v_id));\n\
          int i = 0;\n\
          do { i++; } while (i < 3);\n\
          while (i > 0) { i -= 1; if (i == 1) continue; color.r += 0.1; }\n\
          gl_FragDepth = color.r;\n\
        }\n";
    let p = program(vs, fs, &webgl2());
    assert_eq!(p.attributes[0].location, 0);
    assert_eq!(
        p.attributes
            .iter()
            .find(|a| a.name == "a_position")
            .map(|a| a.location),
        Some(2)
    );
    assert!(p.writes_depth);
    assert_eq!(
        p.outputs.iter().map(|o| o.location).collect::<Vec<_>>(),
        [0, 1]
    );
    // std140's offsets.
    let find = |name: &str| {
        p.uniforms
            .iter()
            .find(|u| u.name == name)
            .unwrap_or_else(|| panic!("{name}: {:?}", p.uniforms))
            .clone()
    };
    assert_eq!(find("Scene.view").offset, 0);
    assert_eq!(find("Scene.sun").offset, 64);
    assert_eq!(find("Scene.time").offset, 76);
    assert_eq!(find("Scene.small").offset, 80);
    assert_eq!(find("Scene.list[0]").offset, 112);
    assert_eq!(find("Scene.list[0]").array_stride, 16);
    assert_eq!(find("lit").offset, 16);
    let scene = p
        .blocks
        .iter()
        .find(|b| b.name == "Scene")
        .expect("the block");
    assert_eq!(scene.size, 160);
}

#[test]
fn a_link_matches_varyings_and_types() {
    let vs = "varying vec2 v_a; void main() { gl_Position = vec4(0.0); }";
    let fs_missing = "precision mediump float; varying vec2 v_b; void main() { gl_FragColor = vec4(v_b, 0.0, 1.0); }";
    let fs_type =
        "precision mediump float; varying vec3 v_a; void main() { gl_FragColor = vec4(v_a, 1.0); }";
    let v = compile(vs, Stage::Vertex, &webgl1()).unwrap();
    for (fs, why) in [
        (fs_missing, "not found in vertex shader"),
        (fs_type, "differ between vertex and fragment shaders"),
    ] {
        let f = compile(fs, Stage::Fragment, &webgl1()).unwrap();
        let log = link(&v, &f, &LinkOptions::default()).expect_err(fs);
        assert!(log.contains(why), "{log}");
    }
    // Bound attribute locations are kept.
    let v = compile(TRIANGLE_VS, Stage::Vertex, &webgl1()).unwrap();
    let f = compile(TRIANGLE_FS, Stage::Fragment, &webgl1()).unwrap();
    let options = LinkOptions {
        attribute_locations: vec![("a_uv".to_owned(), 5)],
        ..LinkOptions::default()
    };
    let p = link(&v, &f, &options).unwrap();
    let locations: Vec<(String, u32)> = p
        .attributes
        .iter()
        .map(|a| (a.name.clone(), a.location))
        .collect();
    assert_eq!(
        locations,
        [("a_position".to_owned(), 0), ("a_uv".to_owned(), 5)]
    );
}

#[test]
fn a_partner_of_either_stage_compiles_and_links() {
    let es3_fs = "#version 300 es\nprecision highp float;\nflat in uint v_id;\nin vec2 v_uv[2];\nin mat2 v_m;\nout vec4 color;\nvoid main() { color = vec4(float(v_id), v_uv[1], v_m[0][1]); }\n";
    let es3_vs = "#version 300 es\nin vec4 a;\nvoid main() { gl_Position = a; }\n";
    for (source, stage, options) in [
        (TRIANGLE_VS, Stage::Vertex, webgl1()),
        (TRIANGLE_FS, Stage::Fragment, webgl1()),
        (es3_vs, Stage::Vertex, webgl2()),
        (es3_fs, Stage::Fragment, webgl2()),
    ] {
        let shader = compile(source, stage, &options).unwrap();
        let other_stage = if stage == Stage::Vertex {
            Stage::Fragment
        } else {
            Stage::Vertex
        };
        let other = compile(&crate::partner(&shader), other_stage, &options)
            .unwrap_or_else(|log| panic!("{log}"));
        let (v, f) = if stage == Stage::Vertex {
            (&shader, &other)
        } else {
            (&other, &shader)
        };
        link(v, f, &LinkOptions::default()).unwrap_or_else(|log| panic!("{log}"));
    }
}

#[test]
fn a_constant_divisor_of_zero_is_left_undefined_not_refused() {
    // The nightly glsl_parse fuzz's: GLSL leaves `n %= 0` and
    // `mod(11.0, 0.0)` undefined where naga refuses an integer's constant
    // divisor of zero and a constant quotient that is not finite; both
    // compile, and their translations validate.
    let vs = "#version 300 es\nin vec4 p;\nvoid main() { gl_Position = p; }\n";
    let fs = "#version 300 es\nprecision highp float;\nprecision highp int;\n\
        uniform int s;\nuniform uint u;\nout vec4 color;\n\
        int pick(int a) { int n = a; n %= 0; n = n / 0; n /= 0;\n\
          ivec2 v = ivec2(a) / ivec2(0, 1); uint w = u % 0u; uvec3 x = uvec3(u) / uvec3(0u);\n\
          return n + v.x + int(w) + int(x.y); }\n\
        void main() { float r = mod(11.0, 0.0); vec2 m = mod(vec2(1.0, 2.0), 0.0);\n\
          color = vec4(float(pick(s)), r, m); }\n";
    program(vs, fs, &webgl2());
    let fs1 = "precision highp float;\nvoid main() { float c = 1.0;\n\
        float r = c * mod(11.0, 0.0); gl_FragColor = vec4(r); }\n";
    let vs1 = "attribute vec4 p;\nvoid main() { gl_Position = p; }\n";
    program(vs1, fs1, &webgl1());
}

#[test]
fn an_index_a_comma_makes_out_of_range_is_clamped_not_refused() {
    // The nightly glsl_parse fuzz's: `v_uv[(x, 5)]` compiles (a comma's
    // value is no constant expression), and naga refused its translation,
    // which folds to a constant index out of range. WebGL makes such an
    // access safe: the index is clamped. As a variable's, a vector's, a
    // matrix's and a uniform array's.
    let vs = "#version 300 es\nin vec4 p;\nuniform vec4 u_a[3];\nout vec2 v_uv[2];\n\
        void main() { mat2 m = mat2(1.0); vec3 c = vec3(0.0); float k = 1.0;\n\
          v_uv[0] = vec2(0.0); v_uv[1] = vec2(0.0);\n\
          v_uv[k, 5] -= -k, 2.0; c[k, 7] = m[k, 4].x + u_a[k, 9].y + c[k, -1];\n\
          gl_Position = p + vec4(c, 0.0); }\n";
    let fs = "#version 300 es\nprecision highp float;\nin vec2 v_uv[2];\nout vec4 color;\n\
        void main() { color = vec4(v_uv[1], v_uv[0]); }\n";
    program(vs, fs, &webgl2());
}

#[test]
fn a_float_of_constants_that_is_no_finite_number_is_left_to_the_run() {
    // The nightly glsl_parse fuzz's: `2./00.F` compiles, GLSL leaving
    // its value undefined, and naga refused its translation, which
    // folds to an infinite float. As a quotient, a product past the
    // largest float, a vector's quotient and a NaN, each left to the run.
    let vs = "#version 300 es\nin vec4 p;\nvoid main() { gl_PointSize = 2./00.F;\n\
        float big = 3.0e38 * 10.0; vec2 v = vec2(1.0, -1.0) / vec2(0.0);\n\
        gl_Position = p + vec4(big, v, 0.0); }\n";
    let fs = "#version 300 es\nprecision highp float;\nout vec4 color;\n\
        void main() { color = vec4(0.0 / 0.0); }\n";
    program(vs, fs, &webgl2());
}

/// Nested function-like macros whose arguments are used again in their
/// bodies make far more tokens than any output: the expansion is bounded
/// as a whole, its arguments' expansions and substitutions too, and the
/// shader refused (2026-11-20, the nightly fuzz run's glsl_parse: 2 GB
/// from 3 KB of source).
#[test]
fn a_macro_expansion_too_large_is_refused_not_made() {
    // A(C(1)) substitutes fifteen copies of C(1)'s 759,375 tokens, and
    // DROP outputs none of them.
    let source = "#define A(x) x x x x x x x x x x x x x x x\n\
                  #define C(x) A(A(A(A(A(x)))))\n\
                  #define DROP(x)\n\
                  void main() { DROP(A(C(1))); }\n";
    let began = std::time::Instant::now();
    let said = error(source, Stage::Vertex, &webgl1());
    assert!(said.contains("macro expansion too large"), "{said}");
    assert!(began.elapsed() < std::time::Duration::from_secs(20));
    // A macro used as a shader uses one expands as ever.
    let source = "#define TWICE(x) ((x) + (x))\n\
                  void main() { gl_Position = vec4(TWICE(TWICE(0.25))); }\n";
    compile(source, Stage::Vertex, &webgl1()).expect("it compiles");
}

/// A fragment shader of WebGL 2 whose `main` is `body`, `g` and `f()` at
/// hand, linked.
fn es3_body(body: &str) -> Program {
    let fs = format!(
        "#version 300 es\nprecision highp float;\nuniform float x; uniform int n;\n\
         out vec4 color; float g = 1.0; int a[4];\n\
         float f() {{ g += 1.0; return g; }}\nvoid main() {{ {body} }}"
    );
    let vs = "#version 300 es\nvoid main() { gl_Position = vec4(0.0); }";
    program(vs, &fs, &webgl2())
}

/// What a shader may nest, or write in one expression, naga reads: it
/// takes 200 levels, one a bracket, and 127 braces. A sum of two hundred
/// terms compiled and did not link (glsl_parse, CI 50474178374,
/// 50611759752 and 51321638899: a chain of `&` 220 long).
#[test]
fn what_compiles_is_not_nested_too_deeply_to_link() {
    let most = crate::MAX_GLSL_OPERATORS;
    for (one, op) in [("x", " + "), ("x", " * "), ("x", " - ")] {
        let chain = vec![one; most + 1].join(op);
        es3_body(&format!("color = vec4({chain});"));
    }
    for op in [" & ", " | ", " ^ ", " / ", " % ", " << "] {
        let chain = vec!["n"; most + 1].join(op);
        es3_body(&format!("color = vec4(float({chain}));"));
    }
    for op in [" && ", " || ", " ^^ "] {
        let chain = vec!["(x > 0.0)"; most / 2].join(op);
        es3_body(&format!("color = vec4(({chain}) ? 1.0 : 0.0);"));
    }
    // As deep as `MAX_GLSL_DEPTH` lets each of these be.
    let deepest = |make: &dyn Fn(usize) -> String| {
        let mut linked = 0;
        for depth in 1..=crate::MAX_GLSL_DEPTH {
            let body = make(depth);
            let fs = format!(
                "#version 300 es\nprecision highp float;\nuniform float x; uniform int n;\n\
                 out vec4 color; int a[4];\nvoid main() {{ {body} }}"
            );
            if compile(&fs, Stage::Fragment, &webgl2()).is_ok() {
                es3_body(&body);
                linked = depth;
            }
        }
        linked
    };
    let nested = |open: &'static str, middle: &'static str, close: &'static str| {
        move |depth: usize| format!("{}{middle}{}", open.repeat(depth), close.repeat(depth))
    };
    let index = nested("a[", "n", "]");
    assert!(deepest(&|d| format!("color = vec4(float({}));", index(d))) >= 20);
    assert!(
        deepest(&nested(
            "for (int i = 0; i < n; i++) ",
            "color = vec4(x);",
            ""
        )) >= 40
    );
    assert!(deepest(&nested("for (;;) { ", "break;", " }")) >= 20);
    assert!(deepest(&nested("if (x > 0.0) ", "color = vec4(x);", "")) >= 40);
    assert!(deepest(&nested("do ", "n;", " while (x > 0.0);")) >= 40);
    assert!(
        deepest(&nested(
            "switch (n) { case 1: color = vec4(x); case 2: ",
            "break;",
            " }"
        )) >= 20
    );
    // The deepest statement around the longest expression.
    let long = format!("color = vec4({});", vec!["x"; most + 1].join(" + "));
    assert!(deepest(&|d| format!("{}{long}", "for (;;) ".repeat(d))) >= 40);
}

/// What one case declares is the whole switch's: a later one may use it
/// (glsl_parse, nightly 52099772294), and assigns it when it is reached.
#[test]
fn a_case_uses_what_an_earlier_one_declared() {
    for (body, assigned) in [
        // Falling through, and not.
        (
            "switch (n) { case 5: int k = 1; case 6: k += 2; break; default: k = 7; }",
            "_k = 1i;",
        ),
        (
            "switch (n) { case 5: int k = 1; break; default: k = 7; color.r = float(k); }",
            "_k = 1i;",
        ),
        (
            "switch (n) { case 1: float b[2] = float[2](x, 2.0), c; case 2: c = b[1]; color.r = c; }",
            "_b = ",
        ),
        // A constant is its value wherever it is used.
        (
            "switch (n) { case 1: const int k = 3; color.r = 1.0; case 2: color.g = float(a[k]); }",
            "_k: i32 = 3i;",
        ),
        // In a loop, which it may go on with.
        (
            "for (int i = 0; i < 4; i++) { switch (i) { case 1: int k = i; case 2: k++; continue; } }",
            "_k = ",
        ),
    ] {
        let p = es3_body(body);
        let main = p
            .fragment
            .split_once("fn main_")
            .or(p.fragment.split_once("main("));
        assert!(main.unwrap().1.contains(assigned), "{body}\n{}", p.fragment);
    }
}

/// A call is made before what comes after it is read, though that is
/// written on a line of its own.
#[test]
fn a_call_comes_before_what_is_read_after_it() {
    let long = vec!["g"; 60].join(" + ");
    for body in [
        format!("color = vec4(f() + ({long}));"),
        format!("color = vec4(max(f(), {long}));"),
    ] {
        let p = es3_body(&body);
        let main = &p.fragment[p
            .fragment
            .find("fn main_")
            .or(p.fragment.find("main("))
            .unwrap()..];
        let call = main.find("_f()").expect("the call");
        let read = main.find("_g + ").expect("the sum");
        assert!(call < read, "{main}");
    }
}

/// Cutting an expression up costs what its length does: twice the
/// operators, about twice the text, and no more than `MAX_GLSL_OPERATORS`
/// are taken of one, however they are grouped or given as arguments.
#[test]
fn a_long_expression_is_translated_in_its_length() {
    let size = |n: usize| {
        let sum = vec!["x"; n + 1].join(" + ");
        es3_body(&format!("color = vec4({sum});")).fragment.len()
    };
    let (none, half, whole) = (size(0), size(250), size(500));
    assert!(
        whole - none <= (half - none) * 9 / 4,
        "{none} {half} {whole}"
    );
    let half = vec!["x"; 300].join(" + ");
    for body in [
        format!("color = vec4(({half}) * ({half}));"),
        format!("color = vec4(max({half}, {half}));"),
    ] {
        let fs = format!(
            "#version 300 es\nprecision highp float; uniform float x; out vec4 color;\n\
             void main() {{ {body} }}"
        );
        assert!(error(&fs, Stage::Fragment, &webgl2()).contains("Expression too complex"));
    }
}

/// The link's error of a fragment shader with `declarations`, whose
/// colour is `body`.
fn link_error(declarations: &str, body: &str) -> Option<String> {
    let fs = format!(
        "#version 300 es\nprecision highp float;\n{declarations}\nout vec4 color;\n\
         void main() {{ color = {body}; }}"
    );
    let vs = "#version 300 es\nvoid main() { gl_Position = vec4(0.0); }";
    let v = compile(vs, Stage::Vertex, &webgl2()).expect("the vertex shader");
    let f = compile(&fs, Stage::Fragment, &webgl2()).unwrap_or_else(|log| panic!("{log}"));
    link(&v, &f, &LinkOptions::default()).err()
}

/// A block with `float list[200000000]` was an "Internal error" at the
/// link, 3.2 GB being more than naga takes (2026-12-24, a push's fuzz run
/// of glsl_parse); and one a little over the limit linked.
#[test]
fn a_block_over_the_limit_pages_read_does_not_link() {
    let said = |members: &str, body: &str| {
        link_error(
            &format!("struct Few {{ float a, b, c; }};\nuniform Data {{ {members} }} d;"),
            body,
        )
    };
    let over = |bytes: u64| {
        Some(format!(
            "Fragment shader uniform block 'Data' of {bytes} bytes exceeds \
             MAX_UNIFORM_BLOCK_SIZE (65536).\n"
        ))
    };
    assert_eq!(
        said("vec3 v; float list[200000000]; mat2 m;", "vec4(d.v, 1.0)"),
        over(16 + 3_200_000_000 + 32)
    );
    // At the limit and one element past it, a scalar's stride, a struct's,
    // a nested array's and a matrix's of either order.
    for (member, body, size, most) in [
        ("float a", "vec4(d.a[1])", 16, 4096),
        ("Few a", "vec4(d.a[1].b)", 16, 4096),
        ("mat4x2 a", "vec4(d.a[1][0], 0.0, 0.0)", 64, 1024),
        (
            "layout(row_major) mat4x2 a",
            "vec4(d.a[1][0], 0.0, 0.0)",
            32,
            2048,
        ),
    ] {
        assert_eq!(said(&format!("{member}[{most}];"), body), None, "{member}");
        assert_eq!(
            said(&format!("{member}[{}];", most + 1), body),
            over(size * (most + 1)),
            "{member}"
        );
    }
    // Scalars and a vector together in sixteen bytes.
    assert_eq!(said("vec3 v; float f; vec4 a[4095];", "d.a[1]"), None);
    // Sizes do not wrap round to a small one: 2^32 bytes and sixteen, nor
    // sixteen members of 2^60 each.
    assert_eq!(
        said("float a[268435457];", "vec4(d.a[1])"),
        over(4_294_967_312)
    );
    let members: String = (0..16).map(|n| format!("A a{n}[1073741824]; ")).collect();
    let declared =
        format!("struct A {{ float a[67108864]; }};\nuniform Data {{ {members}}} d[2000000000];");
    assert_eq!(
        link_error(&declared, "vec4(d[1].a1[1].a[1])"),
        over(u64::MAX)
    );
}

/// A sampler or a block of an array is a line of the translation each:
/// more than a stage has are refused before one is written.
#[test]
fn a_stage_of_too_many_uniforms_does_not_link() {
    let began = std::time::Instant::now();
    let texture = "texture(s[1], vec2(0.0))";
    for (declarations, body, error) in [
        ("uniform sampler2D s[16];", texture, None),
        (
            "uniform sampler2D s[17];",
            texture,
            Some("samplers exceed MAX_TEXTURE_IMAGE_UNITS (16)"),
        ),
        (
            "uniform sampler2D s[2000000000]; uniform sampler2D t[2000000000];",
            "texture(s[1], vec2(0.0)) + texture(t[1], vec2(0.0))",
            Some("samplers exceed MAX_TEXTURE_IMAGE_UNITS (16)"),
        ),
        ("uniform D { vec4 v; } d[12];", "d[1].v", None),
        (
            "uniform D { vec4 v; } d[2000000000];",
            "d[1].v",
            Some("uniform blocks exceed MAX_FRAGMENT_UNIFORM_BLOCKS (12)"),
        ),
        ("uniform vec4 a[1024];", "a[1]", None),
        (
            "uniform vec4 a[1024]; uniform float b;",
            "a[1] + b",
            Some("uniforms exceed MAX_FRAGMENT_UNIFORM_VECTORS (1024)"),
        ),
        (
            "struct A { float a[100000000]; }; uniform A a[2000000000];",
            "vec4(a[1].a[1])",
            Some("uniforms exceed MAX_FRAGMENT_UNIFORM_VECTORS (1024)"),
        ),
        // What no code uses takes nothing, nor what a function that is
        // never called does: shaders declare more than they use.
        ("uniform vec4 a[2000000000];", "vec4(0.0)", None),
        (
            "uniform vec4 a[1000]; uniform vec4 b[1000]; uniform vec4 c[1000];\n\
             uniform sampler2D s[16]; uniform sampler2D t[16];\n\
             vec4 other() { return b[1] + texture(t[1], vec2(0.0)); }",
            "a[1] + texture(s[1], vec2(0.0))",
            None,
        ),
    ] {
        let said = link_error(declarations, body);
        let expected = error.map(|error| format!("Fragment shader {error}.\n"));
        assert_eq!(said, expected, "{declarations}");
    }
    assert!(began.elapsed() < std::time::Duration::from_secs(5));
}

/// A pixel's own variables, and a struct no memory would hold, are
/// refused where they are declared.
#[test]
fn a_variable_too_large_does_not_compile() {
    let compiles = |source: &str| {
        let source = format!("#version 300 es\n{source}");
        compile(&source, Stage::Vertex, &webgl2()).err()
    };
    let refused = |source: &str| {
        let said = compiles(source).unwrap_or_else(|| panic!("compiled: {source}"));
        assert!(said.contains("too large"), "{said}");
    };
    // 64 KB of floats, wherever they are declared.
    for (before, after) in [
        ("float a", "; void main() {}"),
        ("void main() { float a", "; }"),
        ("out float a", "; void main() {}"),
        ("void f(float a", ") {} void main() {}"),
    ] {
        refused(&format!("{before}[16384]{after}"));
        refused(&format!("{before}[2000000000]{after}"));
        assert_eq!(
            compiles(&format!("{before}[16383]{after}")),
            None,
            "{before}"
        );
    }
    refused("float[16384] f(); void main() {}");
    // 16 MB of them together.
    let many = |count: usize| {
        let all: String = (0..count).map(|n| format!("vec4 a{n}[4095];\n")).collect();
        format!("{all}void main() {{}}")
    };
    assert_eq!(compiles(&many(256)), None);
    refused(&many(257));
    refused("struct A { float a[70000000]; }; struct B { A x; A y; }; void main() {}");
    // Each struct two of the one before: refused early, not walked.
    let mut nested = "struct S0 { float a; float b; };".to_owned();
    for n in 1..60 {
        nested += &format!("\nstruct S{n} {{ S{0} a; S{0} b; }};", n - 1);
    }
    refused(&format!("{nested}\nvoid main() {{}}"));
    // The largest there may be links.
    let vs = "#version 300 es\nfloat a[16383];\nvoid main() { gl_Position = vec4(a[3]); }";
    program(vs, "#version 300 es\nvoid main() {}", &webgl2());
}

/// A shader made of a library's parts has functions no one calls, which
/// read what nothing else does: their textures were an "Internal error"
/// at the link.
#[test]
fn a_function_no_one_calls_is_not_written() {
    let vs = "#version 300 es\nuniform sampler2D up;\nuniform vec4 by;\n\
              float rises(vec2 at) { return texture(up, at).x + by.y; }\n\
              void main() { gl_Position = vec4(0.0); }";
    let fs = "#version 300 es\nprecision mediump float;\n\
              uniform sampler2D seen;\nuniform sampler2D unseen[2];\nuniform vec4 tint;\n\
              uniform Data { vec4 v; } data;\nout vec4 color;\n\
              vec4 inner() { return texture(unseen[1], tint.xy) + data.v; }\n\
              vec4 outer() { return inner(); }\n\
              vec4 called() { return texture(seen, vec2(0.0)); }\n\
              void main() { color = called(); }";
    let linked = program(vs, fs, &webgl2());
    let samplers: Vec<&str> = linked.samplers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(samplers, ["seen"]);
    assert!(linked.fragment.contains("called") && !linked.fragment.contains("inner"));
}
