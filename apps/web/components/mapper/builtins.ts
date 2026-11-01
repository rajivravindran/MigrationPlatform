/**
 * Built-in transformations the designer offers (transform worker
 * `migration_worker/builtins.py`). Each entry describes the step's settings
 * so the Step settings panel can render a form for `args`.
 */

export type ParamKind = "text" | "number" | "boolean" | "select" | "pairs" | "list" | "date";

export type BuiltinParam = {
  key: string;
  label: string;
  kind: ParamKind;
  placeholder?: string;
  hint?: string;
  options?: { value: string; label: string }[];
  default?: unknown;
};

export type Builtin = {
  fn: string;
  name: string;
  hint: string;
  about: string;
  params: BuiltinParam[];
  keywords?: string;
};

/** Common strftime formats offered as suggestions for date settings. */
export const DATE_FORMATS = [
  { value: "%Y-%m-%d", label: "2026-11-14 (YYYY-MM-DD)" },
  { value: "%d/%m/%Y", label: "14/11/2026 (DD/MM/YYYY)" },
  { value: "%m/%d/%Y", label: "11/14/2026 (MM/DD/YYYY)" },
  { value: "%d.%m.%Y", label: "14.11.2026 (DD.MM.YYYY)" },
  { value: "%Y%m%d", label: "20261114 (YYYYMMDD)" },
  { value: "%d %b %Y", label: "14 Nov 2026" },
  { value: "%Y-%m-%dT%H:%M:%S", label: "2026-11-14T09:30:00" }
];

export const BUILTINS: Builtin[] = [
  {
    fn: "builtin.trim",
    name: "Trim spaces",
    hint: "remove outer spaces",
    about: "Removes spaces (or the characters you list) at the start and end.",
    params: [{ key: "chars", label: "Characters", kind: "text", placeholder: "spaces", hint: "Leave empty to trim whitespace." }]
  },
  { fn: "builtin.uppercase", name: "Upper case", hint: "SILVA", about: "Every letter upper case.", params: [], keywords: "capital caps" },
  { fn: "builtin.lowercase", name: "Lower case", hint: "silva", about: "Every letter lower case.", params: [] },
  {
    fn: "builtin.title",
    name: "Title case",
    hint: "ana silva → Ana Silva",
    about: "First letter of each word upper case, the rest lower case (O'Brien, Anne-Marie).",
    params: [],
    keywords: "capital name proper"
  },
  {
    fn: "builtin.date_format",
    name: "Format date",
    hint: "2026-11-14 → 14/11/2026",
    about: "Reads a date in one format and writes it in another.",
    params: [
      { key: "input", label: "From", kind: "date", placeholder: "%Y-%m-%d", hint: "Leave empty for ISO dates." },
      { key: "output", label: "To", kind: "date", placeholder: "%d/%m/%Y", default: "%Y-%m-%d" }
    ],
    keywords: "date time reformat"
  },
  {
    fn: "builtin.lookup",
    name: "Map values",
    hint: "GOLD → Gold",
    about: "Replaces each listed value with another. Values not listed become the default.",
    params: [
      { key: "table", label: "Pairs", kind: "pairs", placeholder: "GOLD = Gold\nPLATINUM = Platinum", hint: "One per line: from = to." },
      { key: "default", label: "If not listed", kind: "text", placeholder: "(empty)" }
    ],
    keywords: "lookup map translate code country"
  },
  {
    fn: "builtin.join",
    name: "Join fields",
    hint: "first + last name",
    about: "Joins the values of several fields (or the value and extra text) with a separator, skipping empty ones.",
    params: [
      { key: "separator", label: "Separator", kind: "text", default: " ", placeholder: "a space" },
      { key: "keep_empty", label: "Keep empty parts", kind: "boolean" }
    ],
    keywords: "concat combine merge"
  },
  {
    fn: "builtin.default",
    name: "Default if empty",
    hint: "fill blanks",
    about: "Uses this value when the field is empty or missing.",
    params: [{ key: "value", label: "Value", kind: "text" }],
    keywords: "blank missing fallback"
  },
  {
    fn: "builtin.coerce",
    name: "Convert type",
    hint: '"2" → 2',
    about: "Turns text into a number, a whole number, true/false or text.",
    params: [
      {
        key: "to",
        label: "Type",
        kind: "select",
        default: "integer",
        options: [
          { value: "integer", label: "whole number" },
          { value: "number", label: "number" },
          { value: "boolean", label: "true / false" },
          { value: "string", label: "text" }
        ]
      }
    ],
    keywords: "number integer cast convert"
  },
  {
    fn: "builtin.regex_replace",
    name: "Find and replace",
    hint: "regular expression",
    about: "Replaces every match of a regular expression.",
    params: [
      { key: "pattern", label: "Find (regex)", kind: "text", placeholder: "[^0-9+]" },
      { key: "replacement", label: "Replace with", kind: "text", placeholder: "(nothing)" },
      { key: "ignore_case", label: "Ignore case", kind: "boolean" }
    ],
    keywords: "regex replace clean digits"
  },
  {
    fn: "builtin.substring",
    name: "Part of text",
    hint: "characters 0–3",
    about: "Keeps the characters from Start up to (not including) End.",
    params: [
      { key: "start", label: "Start", kind: "number", default: 0 },
      { key: "end", label: "End", kind: "number", placeholder: "end of text" }
    ],
    keywords: "substring slice truncate"
  },
  {
    fn: "builtin.split",
    name: "Split text",
    hint: "a,b → [a, b]",
    about: "Splits text into a list at the separator.",
    params: [{ key: "separator", label: "Separator", kind: "text", default: "," }]
  },
  {
    fn: "builtin.null_if",
    name: "Empty if equal",
    hint: "N/A → (empty)",
    about: "Sends no value when the field equals this text.",
    params: [{ key: "equals", label: "Equals", kind: "text", placeholder: "N/A" }],
    keywords: "null blank"
  },
  {
    fn: "builtin.hash",
    name: "Hash",
    hint: "sha256",
    about: "Replaces the value with its hash (for pseudonymised identifiers).",
    params: [
      {
        key: "algorithm",
        label: "Algorithm",
        kind: "select",
        default: "sha256",
        options: ["sha256", "sha512", "sha1", "md5"].map((v) => ({ value: v, label: v }))
      }
    ],
    keywords: "anonymise pseudonymise"
  }
];

export function builtinFor(fn: string | undefined): Builtin | undefined {
  return BUILTINS.find((b) => b.fn === fn);
}

/** "GOLD = Gold" lines ↔ {GOLD: "Gold"}. */
export function pairsToTable(text: string): Record<string, string> {
  const out: Record<string, string> = {};
  const lines = text.includes("\n") ? text.split("\n") : text.split(",");
  for (const line of lines) {
    const i = line.indexOf("=");
    if (i < 0) continue;
    const k = line.slice(0, i).trim();
    if (k) out[k] = line.slice(i + 1).trim();
  }
  return out;
}

export function tableToPairs(table: unknown): string {
  if (typeof table !== "object" || table === null) return "";
  return Object.entries(table as Record<string, unknown>)
    .map(([k, v]) => `${k} = ${v ?? ""}`)
    .join("\n");
}

/** Default args for a newly added built-in step (only keys with defaults). */
export function defaultArgs(b: Builtin): Record<string, unknown> | undefined {
  const args: Record<string, unknown> = {};
  for (const p of b.params) if (p.default !== undefined) args[p.key] = p.default;
  return Object.keys(args).length ? args : undefined;
}
