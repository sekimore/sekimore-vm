#!/bin/sh
# The LLM summary step of Issue #9, as an interface only (HUMAN_SUMMARY_CMD replaces it).
# stdin: the unified diff of the definition (the agent's text). stdout: JSON
#   {"summary": "<a few sentences for the person>", "flags": ["<a risk worth a look>", ...]}
# A real command runs a model with no tools and nothing but this diff; its answer is advice
# shown to the person, never a gate. This stub calls nothing.
cat > /dev/null
printf '%s\n' '{"summary": "no LLM configured", "flags": []}'
