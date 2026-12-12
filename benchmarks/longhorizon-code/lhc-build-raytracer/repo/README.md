# Ray tracer contract

Scene JSON: `{"width", "height", "background": [r,g,b], "light": {"pos": [x,y,z], "intensity": f}, "spheres": [{"center": [x,y,z], "radius": r, "albedo": [r,g,b]}]}`.

## Camera
At the origin, looking down -z, 60 degree vertical field of view.
For pixel (x, y), with `asp = width / height` and `half = tan(30 degrees)`:

    ndc_x = (2 * (x + 0.5) / width  - 1) * asp * half
    ndc_y = (1 - 2 * (y + 0.5) / height)     * half
    dir   = normalize((ndc_x, ndc_y, -1))

## Intersection
Sphere (center c, radius r), ray (o, d): `oc = o - c`, `b = dot(oc, d)`,
`k = dot(oc, oc) - r*r`, `disc = b*b - k`; hit when `disc >= 0` at
`t = -b - sqrt(disc)`; keep the smallest `t > 1e-6`.

## Shading
    n = normalize(p - c)
    l = normalize(light_pos - p)
    ndotl = max(0, dot(n, l))
    lit = 0.1 + ndotl * intensity          # ambient 0.1
    color = albedo * lit
Shadow: cast from `p + n * 1e-4` toward `l`; the point is shadowed when a
sphere is hit at `t > 1e-4` AND `t < length(light_pos - p)`.

## Output
    out = clamp(round(255 * color ** (1 / 2.2)), 0, 255)   # gamma 2.2
Background pixels are the scene's `background` 8-bit values, with no gamma.
PPM: `P3`, the scene's width and height, maxval 255, one `r g b` triple per
pixel in row-major order.
