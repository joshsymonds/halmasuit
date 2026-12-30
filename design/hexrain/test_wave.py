"""Run the bundle's cell math through GL transform feedback, without rasterization."""

from array import array
import json
from pathlib import Path
import sys

import moderngl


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


if __name__ == "__main__":
    check(Path(sys.argv[1]), scaled=True)
    check(Path(sys.argv[2]), scaled=False)
