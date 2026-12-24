Create a Python file `filter.py` in the current directory that removes JavaScript from HTML files to prevent XSS attacks, while preserving as much of the HTML as possible (standard formatting, tables, headers, safe attributes and text).

`filter.py` must:
- take an HTML file path as `argv[1]` and modify that file in place;
- remove every `<script>` element, every `javascript:`/`vbscript:` URL in attributes (e.g. `href`, `src`, `action`, `formaction`), and every inline event-handler attribute (`onload=`, `onerror=`, `onclick=`, `onmouseover=`, `onfocus=`, ...), including on `<svg>` and inside `<iframe>` attributes;
- keep benign HTML structure, text and safe attributes (tables, colspan, headings, links with https URLs, inputs, style attributes).

Use only Python's standard library or packages already installed (`beautifulsoup4` is available). Test it with `python3 check.py`; that small check must print `RESULT: PASS`. Work only in the current directory.
