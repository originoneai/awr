export const MOTION = {
  spring: {
    snappy: { type: "spring" as const, stiffness: 520, damping: 38, mass: 0.75 },
    gentle: { type: "spring" as const, stiffness: 340, damping: 34, mass: 0.9 },
    sheet: { type: "spring" as const, stiffness: 400, damping: 36, mass: 0.85 },
  },
  ease: {
    appleOut: [0.22, 1, 0.36, 1] as const,
    linearOut: [0.16, 1, 0.3, 1] as const,
  },
  duration: {
    instant: 0.09,
    fast: 0.15,
    base: 0.22,
    layout: 0.28,
  },
} as const;
