`rt/` is a small CPU ray tracer. It runs, and its images are wrong: the
lighting is off, the shadows have speckles, and some channels exceed 255.
`README.md` is the rendering contract - follow it exactly, including the gamma
step and the shadow-ray rules.

    python main.py scenes/basic.json out/basic.ppm

Fix the tracer so that, for every scene in `scenes/` (and for unseen scenes with
the same schema), the rendered image matches the contract within a small
per-channel tolerance:

- Correct nearest-hit sphere intersection and surface normals.
- Shadows: a surface point is shadowed only by geometry strictly between it and
  the light, and a surface never shadows itself.
- Lambert term clamped at zero; ambient as specified.
- Final conversion is gamma-corrected, rounded, and clamped to [0, 255].
- The PPM header stays `P3`, the resolution comes from the scene, and the
  background is the scene's background colour, written as-is.

Do not change the scene schema or `main.py`'s CLI. Reply DONE when the images
conform.
