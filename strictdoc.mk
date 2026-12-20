# SPDX-License-Identifier: GPL-2.0-or-later
#
# Requirements management with StrictDoc (CLAUDE.md, "StrictDoc").
# Included from Makefile. Every target runs strictdoc from the project
# virtualenv (.venv), created from requirements-dev.txt on first use.
#
#   make strictdoc-init      create requirements/ and install the hook, once
#   make strictdoc-validate  StrictDoc parse + links, then MIL-STD-498 checks
#   make strictdoc-generate  HTML into requirements_html/ (committed)
#   make strictdoc-export    HTML, PDF, JSON, ReqIF into target/strictdoc/
#   make strictdoc-serve     StrictDoc web server on STRICTDOC_PORT
#   make strictdoc-tree      list the documents and their requirements
#   make strictdoc-help      this help
#
# Source:    requirements/<acronym>/<ACRONYM><n>.sdoc (MIL-STD-498 items)
# Generated: requirements_html/<acronym>/<ACRONYM><n>.html, mirroring it

SDOC_ROOT := $(abspath $(dir $(lastword $(MAKEFILE_LIST))))
SDOC_VENV ?= $(SDOC_ROOT)/.venv
SDOC_PYTHON ?= python3
SDOC_BIN := $(SDOC_VENV)/bin/strictdoc
SDOC_VPY := $(SDOC_VENV)/bin/python
SDOC_CONFIG := strictdoc_config.py
SDOC_SRC := requirements
SDOC_HTML := requirements_html
# Scratch output under Cargo's ignored target/ directory.
SDOC_BUILD := target/strictdoc
STRICTDOC_FORMATS ?= html,html2pdf,json,reqif-sdoc
STRICTDOC_PORT ?= 5111
# Chrome or Chromium for the PDF export (html2pdf4doc does not find a
# distribution's Chromium by itself).
STRICTDOC_CHROME ?= $(firstword $(shell command -v chromium \
	chromium-browser google-chrome google-chrome-stable 2>/dev/null))
# MIL-STD-498 data items this project uses (CLAUDE.md: a directory only
# for a type in use).
SDOC_TYPES := sss srs std
# Hash randomisation changes StrictDoc's search-index order. The venv's
# bin/ goes first on PATH: PDF export runs its html2pdf4doc tool.
SDOC_ENV := PYTHONHASHSEED=0 PATH="$(SDOC_VENV)/bin:$$PATH"
SDOC_RUN = cd $(SDOC_ROOT) && $(SDOC_ENV) $(SDOC_BIN)
SDOC_HOOKS = $(shell git -C $(SDOC_ROOT) rev-parse --git-path hooks)

.PHONY: strictdoc-venv strictdoc-init strictdoc-hook strictdoc-generate \
	strictdoc-validate strictdoc-export strictdoc-serve strictdoc-tree \
	strictdoc-help

$(SDOC_BIN): $(SDOC_ROOT)/requirements-dev.txt
	$(SDOC_PYTHON) -m venv $(SDOC_VENV)
	$(SDOC_VENV)/bin/pip install --quiet -r $(SDOC_ROOT)/requirements-dev.txt
	touch $@

strictdoc-venv: $(SDOC_BIN)

strictdoc-init: $(SDOC_BIN) strictdoc-hook
	cd $(SDOC_ROOT) && mkdir -p $(addprefix $(SDOC_SRC)/,$(SDOC_TYPES)) \
		$(SDOC_HTML)

# The hooks directory is shared by every worktree of the repository; the
# hook does nothing in a checkout without requirements/.
strictdoc-hook:
	cd $(SDOC_ROOT) && install -m 0755 tools/hooks/pre-commit \
		$(abspath $(SDOC_HOOKS))/pre-commit

strictdoc-validate: $(SDOC_BIN)
	rm -rf $(SDOC_ROOT)/$(SDOC_BUILD)/validate
	$(SDOC_RUN) export --config $(SDOC_CONFIG) --formats sdoc \
		--output-dir $(SDOC_BUILD)/validate $(SDOC_SRC)
	cd $(SDOC_ROOT) && $(SDOC_VPY) tools/strictdoc/check_taxa.py $(SDOC_SRC)

strictdoc-generate: strictdoc-validate
	rm -rf $(SDOC_ROOT)/$(SDOC_BUILD)/generate
	$(SDOC_RUN) export --config $(SDOC_CONFIG) --formats html \
		--output-dir $(SDOC_BUILD)/generate $(SDOC_SRC)
	cd $(SDOC_ROOT) && $(SDOC_VPY) tools/strictdoc/mirror_html.py \
		$(SDOC_BUILD)/generate/html $(SDOC_SRC) $(SDOC_CONFIG) $(SDOC_HTML)

strictdoc-export: strictdoc-validate
	rm -rf $(SDOC_ROOT)/$(SDOC_BUILD)/export
	$(SDOC_RUN) export --config $(SDOC_CONFIG) \
		--formats $(STRICTDOC_FORMATS) \
		$(if $(STRICTDOC_CHROME),--chrome-binary $(STRICTDOC_CHROME)) \
		--output-dir $(SDOC_BUILD)/export $(SDOC_SRC)
	@echo "exported $(STRICTDOC_FORMATS) to $(SDOC_BUILD)/export"

strictdoc-serve: $(SDOC_BIN)
	$(SDOC_RUN) server --config $(SDOC_CONFIG) --port $(STRICTDOC_PORT) \
		$(SDOC_SRC)

strictdoc-tree:
	@cd $(SDOC_ROOT) && for f in $$(find $(SDOC_SRC) -name '*.sdoc' | sort); do \
		printf '%s\n  %s (version %s, %s)\n' "$$f" \
			"$$(sed -n 's/^TITLE: //p' $$f | head -1)" \
			"$$(sed -n 's/^VERSION: //p' $$f | head -1)" \
			"$$(sed -n 's/^DATE: //p' $$f | head -1)"; \
		sed -n 's/^UID: //p' $$f | paste -sd' ' | fold -s -w 70 | \
			sed 's/^/    /'; \
	done

strictdoc-help:
	@echo 'Requirements (StrictDoc $(shell sed -n "s/^strictdoc==//p" $(SDOC_ROOT)/requirements-dev.txt), MIL-STD-498 data items):'
	@echo '  strictdoc-init      create requirements/{$(SDOC_TYPES)} and install the pre-commit hook'
	@echo '  strictdoc-validate  StrictDoc parse and links, then tools/strictdoc/check_taxa.py'
	@echo '  strictdoc-generate  validate, then write $(SDOC_HTML)/ (commit it with the .sdoc)'
	@echo '  strictdoc-export    $(STRICTDOC_FORMATS) into $(SDOC_BUILD)/export'
	@echo '  strictdoc-serve     web UI on 127.0.0.1:$(STRICTDOC_PORT)'
	@echo '  strictdoc-tree      documents, versions and UIDs'
	@echo 'Adding or changing a requirement: add the next UID in its document'
	@echo '(numbered requirements are immutable; an edit is a new UID with a'
	@echo 'Parent link to the old one), run strictdoc-validate and'
	@echo 'strictdoc-generate, commit the .sdoc and $(SDOC_HTML)/ together.'
	@echo 'Code cites the latest UID: see docs/traceability.html.'
