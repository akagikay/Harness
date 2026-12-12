`raster/` is a tiny software rasterizer: it reads a scene of flat-shaded
triangles, writes a PPM, and prints how many triangles it rendered and culled.
It builds and runs, and its images are wrong. `README.md` is the rendering
contract - follow it exactly.

    cargo run --release -- scenes/basic.txt out.ppm

Make the renderer match the contract for every scene in `scenes/` and for
unseen scenes with the same grammar:

- Back-facing triangles are culled by the signed-area rule, and the reported
  `rendered`/`culled` counts are right.
- The depth test keeps the NEAREST triangle at each pixel.
- Every covered pixel centre is drawn (no missing rows or columns at a
  triangle's edge).
- PPM header and dimensions come from the scene, and the background is exact.

The grader compares your image against a golden image per scene with a small
per-pixel tolerance, and compares the counts exactly. Reply DONE when it
conforms.
