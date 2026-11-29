// Text overlays: one layout definition shared by the live preview (app.js)
// and the renderer that burns text into the frames (worker.js).
//
// An overlay is { text, x, y, size, color, style, start, end } where x, y and
// size are in display pixels of the source picture (after rotation, before
// crop/resize) and start/end are source times in seconds.

export const OV = {
  pad: 0.25, // padding around the text, in units of the font size
  line: 1.2, // line height, in units of the font size
  weight: 600,
  family: 'system-ui, -apple-system, "Segoe UI", Roboto, Arial, sans-serif',
  box: 'rgba(0, 0, 0, 0.6)',
  shadow: 'rgba(0, 0, 0, 0.85)',
  blur: 0.18, // shadow blur, in units of the font size
};

export const OV_STYLES = { shadow: 'Shadow', box: 'Box', plain: 'Plain' };

export function overlayActive(o, t) {
  return String(o.text).trim() !== '' && t + 1e-6 >= o.start && t < o.end - 1e-6;
}

/**
 * Draws one overlay. The context transform must map display pixels to canvas
 * pixels; `pxScale` is the length of one display pixel in canvas pixels
 * (shadow blur is not affected by canvas transforms).
 */
export function drawOverlay(ctx, o, pxScale) {
  const size = o.size, p = size * OV.pad, L = size * OV.line;
  const lines = String(o.text).split('\n');
  ctx.save();
  ctx.font = `${OV.weight} ${size}px ${OV.family}`;
  ctx.textBaseline = 'middle';
  ctx.textAlign = 'left';
  if (o.style === 'box') {
    const w = Math.max(...lines.map((l) => ctx.measureText(l).width));
    ctx.fillStyle = OV.box;
    ctx.fillRect(o.x, o.y, w + 2 * p, lines.length * L + 2 * p);
  }
  if (o.style === 'shadow') {
    ctx.shadowColor = OV.shadow;
    ctx.shadowBlur = size * OV.blur * pxScale;
  }
  ctx.fillStyle = o.color;
  lines.forEach((l, i) => ctx.fillText(l, o.x + p, o.y + p + i * L + L / 2));
  ctx.restore();
}

/**
 * Affine transform [a, b, c, d, e, f] (canvas setTransform order) from source
 * display pixels to output (encoded) pixels, taking rotation, pixel aspect,
 * crop and resize into account. Text drawn through it appears upright once the
 * player applies the rotation stored in the file.
 */
export function displayToOutput({ rotation, preW, preH, codedW, codedH, cropX, cropY, cropW, cropH, outW, outH }) {
  const map = (x, y) => {
    let u, v;
    switch (((rotation % 360) + 360) % 360) {
      case 90: u = y; v = preH - x; break;
      case 180: u = preW - x; v = preH - y; break;
      case 270: u = preW - y; v = x; break;
      default: u = x; v = y;
    }
    const cx = (u * codedW) / preW, cy = (v * codedH) / preH;
    return [((cx - cropX) * outW) / cropW, ((cy - cropY) * outH) / cropH];
  };
  const [e, f] = map(0, 0);
  const [ax, ay] = map(1, 0);
  const [cx, cy] = map(0, 1);
  return [ax - e, ay - f, cx - e, cy - f, e, f];
}
