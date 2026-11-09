"use client";

import { createContext, useCallback, useContext, useEffect, useState } from "react";

export type ThemePreference = "light" | "dark" | "system";
export type Theme = "light" | "dark";

const STORAGE_KEY = "mp-theme";
const DARK_QUERY = "(prefers-color-scheme: dark)";

/**
 * Runs in <head> before first paint so the page never flashes the wrong theme.
 * Keep it self-contained: it is inlined as a string.
 */
export const THEME_INIT_SCRIPT = `(function(){try{var p=localStorage.getItem("${STORAGE_KEY}");if(p!=="light"&&p!=="dark")p=window.matchMedia("${DARK_QUERY}").matches?"dark":"light";document.documentElement.dataset.theme=p}catch(e){document.documentElement.dataset.theme="dark"}})();`;

function readPreference(): ThemePreference {
  try {
    const p = localStorage.getItem(STORAGE_KEY);
    if (p === "light" || p === "dark") return p;
  } catch {}
  return "system";
}

function systemTheme(): Theme {
  return window.matchMedia(DARK_QUERY).matches ? "dark" : "light";
}

type ThemeContextValue = {
  preference: ThemePreference;
  theme: Theme;
  setPreference: (p: ThemePreference) => void;
};

const ThemeContext = createContext<ThemeContextValue>({ preference: "system", theme: "dark", setPreference: () => {} });

export function ThemeProvider({ children }: { children: React.ReactNode }) {
  const [preference, setPref] = useState<ThemePreference>("system");
  const [theme, setTheme] = useState<Theme>("dark");

  useEffect(() => {
    setPref(readPreference());
  }, []);

  useEffect(() => {
    const apply = () => {
      const next = preference === "system" ? systemTheme() : preference;
      document.documentElement.dataset.theme = next;
      setTheme(next);
    };
    apply();
    if (preference !== "system") return;
    const mq = window.matchMedia(DARK_QUERY);
    mq.addEventListener("change", apply);
    return () => mq.removeEventListener("change", apply);
  }, [preference]);

  const setPreference = useCallback((p: ThemePreference) => {
    try {
      if (p === "system") localStorage.removeItem(STORAGE_KEY);
      else localStorage.setItem(STORAGE_KEY, p);
    } catch {}
    setPref(p);
  }, []);

  return <ThemeContext.Provider value={{ preference, theme, setPreference }}>{children}</ThemeContext.Provider>;
}

export function useTheme() {
  return useContext(ThemeContext);
}
