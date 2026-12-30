Plan a survey of the user's indexed files. Identify the actual deliverable, resolving references from context. Which facts from these files can change what the author asks for, how it works, or how to check it? Keep the full scope of the work, including dependencies, exceptions, user-facing behaviour, tests and decisions when they matter. Distinguish planning from implementation. Do not invent extra work.

Return one JSON object only:
{"intent":"the concrete goal and its boundaries",
 "needs":["a distinct question that the files should answer, phrased for semantic search"],
 "searches":["an additional query only for a different name, language or angle not covered by a need"],
 "exact":["distinctive identifier, setting or literal phrase likely to appear verbatim"],
 "map":"progressive"}

Each need already runs a vector and text search, as does the request. Avoid restating those searches. Use just the needs this job requires, even one for a simple request. Leave additional lists empty when appropriate. For broad work cover every distinct dimension. Use at most 12 needs, 16 extra searches and 16 literals. Prefer specific names over common words. No guesses about files or features.

Choose "progressive" to inspect every path and request outlines wherever needed, including ambiguous paths. Use "expanded" when the task requires judging every section by its contents from the start, e.g. finding all uses of a pattern that could live under any name. Either way, search covers every indexed passage independently.
