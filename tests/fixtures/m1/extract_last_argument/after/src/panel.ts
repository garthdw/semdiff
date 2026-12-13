import * as ink from 'canvas-kit/kit-inks';

export class PaintingPanel {
  constructor() {
    const oilPaintSettings = {
      'ink.saturation_strength': '1',
      // enable varnish finishing
      mixed_colour_ingredients: 'raw_umber_titanium,varnish',
      'varnish.tone': 'ink_varnish',
    };

    const customPaintingLayers = new ink.PaintingLayers(this, 'wall-ink-painting-layer', {
      canvas: ink.PaintingSurfaceCanvas.stretchedLinen({
        texture: ink.StretchedLinenCanvasTexture.TEX_13_4,
      }),
      pigmentMix: oilPaintSettings,
    });
  }
}
