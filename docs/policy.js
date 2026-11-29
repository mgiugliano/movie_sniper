// Bitrate policy, shared by the UI (size estimate) and the worker (encoder),
// so the estimate always matches what is actually requested from the encoder.

// bpp: bits per pixel per frame for the hardware encoders.
// cap: never exceed this multiple of the source's own bitrate for the same area.
export const QUALITY = {
  high: { bpp: 0.11, cap: 1.2, label: 'High' },
  balanced: { bpp: 0.065, cap: 0.8, label: 'Balanced' },
  small: { bpp: 0.035, cap: 0.5, label: 'Smaller file' },
};

const clampP = (v, a, b) => Math.min(b, Math.max(a, v));

/** Frame rate of the re-encoded output (speed-ups drop frames to the source rate). */
export function outputFps(job, speed) {
  const fps = job.fps || 30;
  return speed > 1 ? fps : fps * speed;
}

/** Target video bitrate (bits/s) for an encode job from the planner. */
export function videoBitrate(job, quality, speed) {
  const q = QUALITY[quality] || QUALITY.high;
  const fps = outputFps(job, speed);
  const target = q.bpp * job.out_width * job.out_height * fps;
  const area = (job.crop_w * job.crop_h) / (job.coded_width * job.coded_height);
  const srcEquivalent = job.src_bitrate * area * clampP(fps / (job.fps || 30), 0.5, 2);
  return Math.round(clampP(Math.min(target, srcEquivalent * q.cap), 250e3, 150e6));
}

/** AAC bitrate (bits/s) for re-encoded audio with the given channel count. */
export function audioBitrate(channels) {
  return Math.min(320000, Math.max(96000, 64000 * channels));
}

/**
 * Estimated output size in bytes for a planner summary.
 * Copied data is known exactly; re-encoded streams are estimated from their
 * target bitrates (hardware encoders typically land within ±20%).
 */
export function estimateSize(summary, quality) {
  let bytes = summary.copy_bytes + summary.index_bytes;
  let exact = true;
  for (const j of summary.jobs) {
    exact = false;
    if (j.kind === 'video') bytes += videoBitrate(j, quality, summary.speed) * summary.duration / 8;
    if (j.kind === 'audio') bytes += audioBitrate(Math.min(j.channels || 2, 8)) * summary.duration / 8;
  }
  return { bytes, exact };
}
