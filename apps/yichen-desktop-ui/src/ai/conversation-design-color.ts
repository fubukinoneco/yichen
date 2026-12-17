// The chart hues use darker variants for legible small text on paper.
export const designTextPalette = {
  red: { light: "#8C3F34", dark: "#EE947F" },
  violet: { light: "#634B8B", dark: "#BF9DDD" },
  teal: { light: "#1A6259", dark: "#66C2B1" },
  blue: { light: "#2D5C96", dark: "#8AAFE0" },
  amber: { light: "#79501D", dark: "#E6B46C" },
  green: { light: "#3F6237", dark: "#9BC487" },
} as const;

export type DesignTextTone = keyof typeof designTextPalette;
