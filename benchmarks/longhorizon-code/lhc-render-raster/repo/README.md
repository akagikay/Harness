# Software rasterizer contract

## Input
A text scene:

    size <w> <h>
    tri <x0> <y0> <z0> <x1> <y1> <z1> <x2> <y2> <z2> <r> <g> <b>

`x` and `y` are world coordinates in `[-1, 1]` with `y` up. `z` is in `[0, 1]`
with SMALLER meaning NEARER. `r g b` are integers `0..255`. Lines starting with
`#` are comments. The background is `12 18 24`.

## Camera
    sx = (x + 1.0) * 0.5 * (w - 1.0)
    sy = (1.0 - y) * 0.5 * (h - 1.0)

## Triangle
- Signed screen-space area:
  `a2 = (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0)`.
  A triangle with `a2 <= 0` is CULLED.
- Depth of a triangle: the mean of its three vertex `z` values.
- Coverage: pixel `(px, py)` is covered when its centre `(px + 0.5, py + 0.5)`
  has all three edge functions `>= 0`, with
  `e(a, b, p) = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x)`
  for the edges `(v0, v1)`, `(v1, v2)`, `(v2, v0)`.
- Depth test: a covered pixel takes the triangle's colour when its depth is
  strictly less than the pixel's current depth.
- Only pixels inside the image are considered.

## Output
`P3`, the scene's width and height, maxval 255, one `r g b` triple per pixel in
row-major order.

On stdout, exactly one line:

    scene <path>: rendered=<n> culled=<n>
