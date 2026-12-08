# SPDX-License-Identifier: GPL-2.0-or-later
"""StrictDoc project configuration for the e200 SIL laboratory.

Source documents live in requirements/<acronym>/ by MIL-STD-498 data
item (CLAUDE.md, StrictDoc). strictdoc.mk exports them and
tools/strictdoc/mirror_html.py writes the result to requirements_html/,
mirroring the source tree.
"""

from strictdoc.core.project_config import ProjectConfig


def create_config() -> ProjectConfig:
    """Return the project configuration StrictDoc loads."""
    return ProjectConfig(
        project_title="e200 SIL Laboratory",
        project_features=[
            "TABLE_SCREEN",
            "TRACEABILITY_SCREEN",
            "SEARCH",
            "HTML2PDF",
        ],
        include_doc_paths=["/**"],
        section_behavior="[[SECTION]]",
    )
