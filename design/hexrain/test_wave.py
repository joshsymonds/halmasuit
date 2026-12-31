"""Run the bundle's cell math through GL transform feedback, without rasterization."""

from array import array
import json
import math
from pathlib import Path
import sys

import moderngl


def check_edges(gl, shader, pitch):
    # Reuse the compiled ray test, with a single slab rotated about Y.
    # Looking straight down lets us predict where its side and cap meet.
    functions = shader[shader.index("struct Hit"):shader.index("void main()")]
    functions = functions.replace("layout(location = 0) out vec4 fragColor;", "")
    program = gl.program(vertex_shader="#version 330\n" + functions + """
        in vec2 point;
        out vec2 weights;
        uniform float filterRadius;
        void main() {
            Hit a = Hit(1e30, vec2(0), vec3(0), 0., 0., 0.);
            Hit b = a;
            testScale(vec2(0), vec3(point, 100), vec3(0,0,-1), 62., 54., 31., filterRadius, a, b);
            weights = vec2(0);
            weights[int(a.face > 0.)] += a.coverage;
            weights[int(b.face > 0.)] += b.coverage;
        }
    """, varyings=["weights"])
    program["ubuf.gridCellTexels"].value = 11
    program["ubuf.gridCols"].value = 1
    program["ubuf.gridRows"].value = 1
    program["filterRadius"].value = 0.95 * pitch
    texels = array("f", [0.] * 44)
    texels[3] = 6
    texture = gl.texture((11, 1), 4, dtype="f4")
    texture.filter = (moderngl.NEAREST, moderngl.NEAREST)
    texture.use()
    gl.simple_framebuffer((1, 1)).use()
    points = gl.buffer(reserve=5 * 8)
    vao = gl.vertex_array(program, [(points, "2f", "point")])
    output = gl.buffer(reserve=5 * 8)
    for degrees in (0, 5, 45, 89.99, 90, 135, 180):
        theta = math.radians(degrees)
        texels[33], texels[35] = math.sin(theta/2), math.cos(theta/2)
        texture.write(texels)
        face = 31 * abs(math.cos(theta))
        rim = 6 * math.sin(theta)
        # After a half turn the visible rim is on the opposite side.
        sign = 1 if degrees <= 90 else -1
        xs = [-face-rim-pitch, -face-rim, -face+rim, face+rim, face+rim+pitch]
        points.write(array("f", [v for x in xs for v in (sign*x, 0.)]))
        vao.transform(output, mode=moderngl.POINTS)
        values = array("f", output.read())
        assert gl.error == "GL_NO_ERROR"
        pairs = list(zip(values[::2], values[1::2]))
        assert all(0 <= f+r <= 1.0001 for f,r in pairs), pairs
        totals = [f+r for f,r in pairs]
        assert totals[0] == totals[-1] == 0, pairs
        assert all(abs(totals[i] - 0.5) < 0.002 for i in (1,3)), pairs
        if degrees in (5, 45, 135):
            assert abs(pairs[2][0] - 0.5) < 0.002 and pairs[2][1] > 0.3, pairs
            assert pairs[3][1] == 0, pairs
        if degrees in (89.99, 90):
            assert max(f for f,_ in pairs) < 0.015, pairs
    print(f"Face and rim coverage passed at pitch {pitch}")


def check(bundle, *, scaled):
    gl = moderngl.create_standalone_context(backend="egl")
    print(gl.info["GL_RENDERER"])
    # Both programs must use the same pitch as the renderer's allocation.
    pitch = json.loads((bundle / "scene.json").read_text())["shader"]["scatterPitch"]
    assert pitch == 4, pitch
    for name in ("chrome_hexrain_scatter.frag", "chrome_hexrain.frag", "chrome_hexrain_cells.frag"):
        shader = gl.program(
            vertex_shader="""#version 300 es
                out vec2 qt_TexCoord0;
                void main() { qt_TexCoord0 = vec2(0.0); gl_Position = vec4(0.0); }
            """,
            fragment_shader=(bundle / name).read_text(),
        )
        if name != "chrome_hexrain_cells.frag":
            assert "ubuf.scatterPitch" in shader, name
        # The renderer detects reduced target support from the color
        # program. The cell pass must expand its neighbour bounds too.
        assert ("ubuf.turnPitch" in shader) == scaled, name
        shader.release()
    check_edges(gl, (bundle / "chrome_hexrain_desktop.frag").read_text(), 1)
    check_edges(gl, (bundle / "chrome_hexrain.frag").read_text(), 2 if scaled else 1)
    cells = (bundle / "chrome_hexrain_cells.frag").read_text()
    # Reuse the actual qsb output up through the cell functions. Supply
    # sample positions as vertex attributes and read back just the angle.
    functions = cells[cells.index("struct buf"):cells.index("void main()")]
    functions = functions.replace("layout(location = 0) out vec4 fragColor;", "")
    program = gl.program(vertex_shader="#version 330\n" + functions + """
        in vec2 center;
        out float angle;
        void main() { angle = cellFlipPhase(center); }
    """, varyings=["angle"])
    program["ubuf.cellSize"].value = 31
    gl.simple_framebuffer((1, 1)).use()
    for w, h in [
        (1280, 800), (1080, 1920), (1152, 648),
        (5120, 1440), (1440, 5120), (5760, 1080),
    ]:
        program["ubuf.iResolution"].value = (w, h, 1)
        # Sample both directions along each axis and the far corners.
        x, y = w / 2, h / 2 + 26.5
        points = [(x, y), (0, y), (w, y), (x, 0), (x, h), (0, 0), (w, h)]
        coords = gl.buffer(array("f", [v for point in points for v in point]))
        vao = gl.vertex_array(program, [(coords, "2f", "center")])
        output = gl.buffer(reserve=4 * len(points))
        previous = [0.] * len(points)
        for step in range(101):
            program["ubuf.hsStage"].value = 1 + step / 100
            vao.transform(output, mode=moderngl.POINTS)
            angles = array("f", output.read())
            assert gl.error == "GL_NO_ERROR"
            assert all(a <= b <= 1 for a, b in zip(previous, angles)), angles
            if step == 0:
                assert not any(angles), angles
            if step == 30:
                assert angles[0] > 0.8 and max(angles[-2:]) == 0, angles
            if step == 70:
                assert min(angles[:5]) > max(angles[-2:]), angles
            if step == 100:
                assert min(angles) == 1, angles
            previous = angles
        print(f"{w}x{h} unlock wave passed")
        # Capture the actual graphite-to-Satin path at the same lattice
        # positions. Reversing must preserve each tile's delay and weight.
        sign_in = []
        for step in range(101):
            program["ubuf.hsStage"].value = 2 + step / 100
            vao.transform(output, mode=moderngl.POINTS)
            sign_in.append(array("f", output.read()))
            assert gl.error == "GL_NO_ERROR"
        for stage in (1, 2, 3, 2.45):
            program["ubuf.hsStage"].value = stage
            for step in range(101):
                program["ubuf.hsClose"].value = step / 100
                vao.transform(output, mode=moderngl.POINTS)
                angles = array("f", output.read())
                assert gl.error == "GL_NO_ERROR"
                if step == 0:
                    initial = angles
                    previous = [0.] * len(points)
                travel = [abs(a - b) for a, b in zip(angles, initial)]
                assert all(a <= b + 1e-6 <= 1.00001 for a, b in zip(previous, travel)), travel
                progress = [d / max(a, 1 - a) for d, a in zip(travel, initial)]
                expected = sign_in[100 - step]
                assert all(abs(a - b) < 2e-6 for a, b in zip(progress, expected)), (
                    stage, step, progress, expected
                )
                if step == 100:
                    assert min(travel) >= (0.499 if stage == 2.45 else 0.999), travel
                previous = travel
        program["ubuf.hsClose"].value = 0
        print(f"{w}x{h} reverse sign-in shutdown passed")


if __name__ == "__main__":
    check(Path(sys.argv[1]), scaled=True)
    check(Path(sys.argv[2]), scaled=False)
