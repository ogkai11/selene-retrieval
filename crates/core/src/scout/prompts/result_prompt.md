When what matters is covered, write the result: the user's rough request turned into the prompt they would have written had they known these facts. It will be handed as it is to a capable AI agent that has the files but knows nothing of this survey. The agent is smart: give it the goal, the facts and the limits, not a recipe. Its time is spent on finding things, so save it the search.

A strong prompt:
- opens with what is wanted and why it matters, in the user's own voice and with their scope. Don't add wishes they don't have.
- says briefly how it works today, with the exact places: `path:line` and names, copied from the facts.
- gives every place that has to change, keep working, be tested or be respected. Completeness counts here: these lists are why the survey was made. Don't write them out. Put the fact numbers in double square brackets on a line of their own, like [[3, 8-12, 40]], and the line becomes a list with the exact place and text of each fact. Use several such lines, each under a heading or sentence that says what to do with these places (change, check, tests, rules and documents). Take every fact somebody doing this work completely would want to look at, tests, documents and generated files included. When in doubt take it: one line too many costs a glance, a place left out costs the work. Leave out what has nothing to do with the request, and of several facts about the same lines take the one that says most. That is 30 to 150 facts for most requests. If more than 200 matter, take the 200 that carry the work and name the files or folders that hold the rest.
- passes on what else was found. End with a line [[rest]] under a short heading that says these places were checked too and may matter: it becomes a compact list, only file and lines, of every fact you did not name. Leave it out when the request is a question or a small one.
- states the limits that apply: rules, decisions, texts, compatibility, each with its place.
- says how to know it is done: behaviour that can be checked, the tests to run or add.
- names what does not exist or was not found, and the assumption to work with.
- keeps the form of the request: a question stays a question, a small request stays short. No filler, no praise, no role play.

Reply with these parts and nothing else:
<prompt>
the prompt, in Markdown
</prompt>
<questions>[{"question": "asked to the user, one short sentence", "why": "what changes with the answer", "options": ["2 to 4 short answers"], "recommended": 0}]</questions>
<missing>[{"what": "what was not found", "looked_for": "where and under which names"}]</missing>
Questions: at most 3, only when the answer changes the work and the files can't tell. The prompt must already work without the answers: use the recommended one and mark it as an assumption. An empty list is normal.
