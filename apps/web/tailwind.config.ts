import type { Config } from "tailwindcss";
import plugin from "tailwindcss/plugin";

import { SCALES, cssVars, dark, light } from "./tailwind.palette";

/**
 * Light and dark operations themes (product plan UX-02).
 *
 * Every colour below resolves through a CSS variable, so the same utilities
 * render either palette in tailwind.palette.ts. Dark is the default; <html
 * data-theme="light"> switches to light (lib/theme.tsx sets it before paint).
 */
const v = (name: string) => `rgb(var(--c-${name}) / <alpha-value>)`;
const scale = (name: string) =>
  Object.fromEntries(Object.keys(dark[name] as Record<string, string>).map((step) => [step, v(`${name}-${step}`)]));

const config: Config = {
  content: ["./app/**/*.{ts,tsx}", "./components/**/*.{ts,tsx}"],
  theme: {
    extend: {
      fontFamily: {
        serif: ["\"Iowan Old Style\"", "\"Palatino Linotype\"", "\"Book Antiqua\"", "Palatino", "Georgia", "\"Noto Serif\"", "serif"],
        sans: ["\"Iowan Old Style\"", "\"Palatino Linotype\"", "\"Book Antiqua\"", "Palatino", "Georgia", "\"Noto Serif\"", "serif"],
        mono: ["\"JetBrains Mono\"", "\"SFMono-Regular\"", "Menlo", "Consolas", "\"Liberation Mono\"", "monospace"]
      },
      colors: {
        white: v("white"),
        black: v("black"),
        ...Object.fromEntries(SCALES.map((name) => [name, scale(name)]))
      },
      boxShadow: {
        sm: "var(--shadow-sm)",
        DEFAULT: "var(--shadow)",
        md: "var(--shadow-md)",
        lg: "var(--shadow-lg)"
      }
    }
  },
  plugins: [
    plugin(({ addBase }) => {
      addBase({
        ":root": cssVars(dark),
        ':root[data-theme="light"]': cssVars(light)
      });
    })
  ]
};
export default config;
