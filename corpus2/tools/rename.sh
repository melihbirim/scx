#!/bin/bash
# Rename raw shot names to benchmark categories (prefix before the first "_").
cd "${1:-shots}" || exit 1
for f in web_readme_* web_rustdoc_*; do [ -e "$f" ] && mv "$f" "${f#web_}"; done
for f in web_chat_* web_mail_* web_kanban_* web_settings_*; do [ -e "$f" ] && mv "$f" "app_${f#web_}"; done
for f in web_old_*; do [ -e "$f" ] && mv "$f" "webold_${f#web_old_}"; done
for f in xterm_*; do [ -e "$f" ] && mv "$f" "term2_${f#xterm_}"; done
