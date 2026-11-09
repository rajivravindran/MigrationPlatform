# UI redesign — approved designs (30 Oct 2026)

Static, clickable mock-ups (`*.dc.html`) agreed with the product owner while
testing the merged build. Live canvas:
https://claude.ai/artifact/Dx7ZYhGWGQbauMVbHPTSKj (private to the owner).
The files here are a snapshot of that canvas; the data in them is sample data.

Each file is HTML with inline styles. The markup inside `<x-dc>` is the
layout; `renderVals()` in the script at the bottom holds the sample data and
the interactions (tabs, filters, paging). Build the real pages in
`apps/web` with the existing Tailwind tokens (light and dark themes), not by
copying the inline colours.

| File | Page | Fixes |
|------|------|-------|
| `Main.dc.html` | Running job (job detail) | DEF-008, DEF-010 |
| `Migrations.dc.html` | Jobs list: Running now + history | DEF-001, DEF-011 |
| `Start.dc.html` | Upload a file dialog on Jobs | DEF-001 |
| `Designer.dc.html` | Template designer: field pipelines, Python library | DEF-006, DEF-009, DEF-014 |
| `Exceptions.dc.html` | Exceptions grouped by cause | DEF-010 |
| `Executive.dc.html` | Executive overview, read-only | DEF-002, DEF-003, DEF-004 |
| `Activity.dc.html` | Activity (audit trail) | DEF-015 |
| `Versions.dc.html` | Template versions: make active, run again | DEF-016 |

## Product owner's UI rules

1. The concept is called **Jobs** everywhere: sidebar item **Jobs**, button
   **Upload a file**, detail pages **Job #N**.
2. The Jobs page shows only jobs (running first, then history) and an
   **Upload a file** button. Upload accepts CSV, XML, JSON or a `.tar.gz`
   package; the template is chosen automatically from a dropdown (matched by
   columns / record tag) and can be changed. A package lists each file with
   its own template.
3. **No page scrolling** at 1440×900 or 1280×800. Long content goes into
   paginated tables, tabs or fixed panels.
4. Running work shows live **x of y, %, rate and ETA**; jobs running in
   parallel are visible together with how they share each destination's
   limit.
5. The **Executive** workspace is read-only status: what is being migrated,
   migrated vs reconciled, what is blocked, forecast. No action buttons.
6. The template designer must be intuitive: each field is a pipeline of
   steps with the value after each step; Python is **plug and play** (import
   a `.py` file, its functions become reusable steps with settings from
   their parameters, versioned and shared).
7. Light and dark themes both work (toggle in the top bar).
