"""
PDF Reader MCP Server
Provides high-performance PDF reading, outline inspection, and text search tools via MCP stdio.
"""

import logging
import os
import re
import sys
import warnings

# Suppress warnings and pypdf log outputs from polluting stdout/stderr
warnings.filterwarnings("ignore")
logging.getLogger("pypdf").setLevel(logging.ERROR)

from mcp.server.fastmcp import FastMCP
from pypdf import PdfReader

mcp = FastMCP("pdf-reader")


def _clean_path(path: str) -> str:
    path = path.strip().strip("'\"")
    return os.path.abspath(os.path.expanduser(path))


def _parse_page_selection(pages_str: str, total_pages: int) -> list[int]:
    """Parse 1-indexed page ranges like '1-3,5,7' into 0-indexed integer list."""
    if not pages_str or pages_str.strip().lower() in ("all", "*"):
        return list(range(total_pages))

    result: set[int] = set()
    parts = [p.strip() for p in pages_str.split(",") if p.strip()]
    for part in parts:
        if "-" in part:
            start_str, end_str = part.split("-", 1)
            try:
                start = max(1, int(start_str.strip()))
                end = min(total_pages, int(end_str.strip()))
                if start <= end:
                    result.update(range(start - 1, end))
            except ValueError:
                continue
        else:
            try:
                idx = int(part)
                if 1 <= idx <= total_pages:
                    result.add(idx - 1)
            except ValueError:
                continue

    return sorted(result)


@mcp.tool()
def read_pdf(file_path: str, pages: str = "", max_chars: int = 20000) -> str:
    """Read and extract text from a local PDF file.
    
    Args:
        file_path: Absolute or relative file path to the PDF.
        pages: Optional page selection (1-indexed), e.g. "1-5", "1,3,7", or empty for all pages.
        max_chars: Maximum characters to return before truncating (default: 20000).
    """
    clean_p = _clean_path(file_path)
    if not os.path.isfile(clean_p):
        return f"Error: PDF file not found at '{clean_p}'"

    try:
        reader = PdfReader(clean_p)
    except Exception as e:
        return f"Error opening PDF: {e}"

    total_pages = len(reader.pages)
    if total_pages == 0:
        return f"PDF '{os.path.basename(clean_p)}' has 0 pages."

    target_indices = _parse_page_selection(pages, total_pages)
    if not target_indices:
        return f"Error: Specified page range '{pages}' resulted in no valid pages (PDF has {total_pages} pages)."

    output_chunks = []
    current_chars = 0
    truncated = False

    for idx in target_indices:
        page_num = idx + 1
        try:
            page = reader.pages[idx]
            page_text = page.extract_text() or ""
        except Exception as e:
            page_text = f"[Error extracting text from page {page_num}: {e}]"

        header = f"--- Page {page_num}/{total_pages} ({len(page_text)} chars) ---\n"
        chunk = header + page_text + "\n\n"

        if current_chars + len(chunk) > max_chars:
            remaining_budget = max_chars - current_chars
            if remaining_budget > len(header) + 20:
                truncated_chunk = header + page_text[: remaining_budget - len(header) - 50] + "\n[...]\n\n"
                output_chunks.append(truncated_chunk)
            truncated = True
            break
        else:
            output_chunks.append(chunk)
            current_chars += len(chunk)

    result = "".join(output_chunks).strip()
    if truncated:
        next_page = target_indices[len(output_chunks)] + 1 if len(output_chunks) < len(target_indices) else total_pages
        result += f"\n\n[Output truncated at {max_chars} characters. Total pages in PDF: {total_pages}. Use 'pages' parameter (e.g. pages='{next_page}-{total_pages}') to read further.]"

    return result


@mcp.tool()
def get_pdf_info(file_path: str) -> str:
    """Inspect PDF metadata, total page count, encryption status, and outline/bookmarks.
    
    Args:
        file_path: Absolute or relative file path to the PDF.
    """
    clean_p = _clean_path(file_path)
    if not os.path.isfile(clean_p):
        return f"Error: PDF file not found at '{clean_p}'"

    try:
        reader = PdfReader(clean_p)
    except Exception as e:
        return f"Error opening PDF: {e}"

    info_lines = [
        f"File: {os.path.basename(clean_p)}",
        f"Absolute Path: {clean_p}",
        f"File Size: {os.path.getsize(clean_p):,} bytes",
        f"Pages: {len(reader.pages)}",
        f"Encrypted: {reader.is_encrypted}",
    ]

    meta = reader.metadata
    if meta:
        info_lines.append("\nMetadata:")
        for key in ["/Title", "/Author", "/Subject", "/Creator", "/Producer", "/CreationDate", "/ModDate"]:
            if key in meta and meta[key]:
                field_name = key.lstrip("/")
                info_lines.append(f"  {field_name}: {meta[key]}")

    try:
        outline = reader.outline
        if outline:
            info_lines.append("\nTable of Contents / Outline:")
            def _extract_outline(items, level=0):
                lines = []
                for item in items:
                    if isinstance(item, list):
                        lines.extend(_extract_outline(item, level + 1))
                    elif hasattr(item, "title"):
                        indent = "  " * (level + 1)
                        try:
                            page_dest = reader.get_destination_page_number(item) + 1
                            lines.append(f"{indent}- {item.title} (Page {page_dest})")
                        except Exception:
                            lines.append(f"{indent}- {item.title}")
                return lines
            info_lines.extend(_extract_outline(outline)[:50])
    except Exception:
        pass

    return "\n".join(info_lines)


@mcp.tool()
def search_pdf(file_path: str, query: str, max_matches: int = 15, context_chars: int = 150) -> str:
    """Search for text or keywords in a PDF file, returning matching pages and surrounding context snippets.
    
    Args:
        file_path: Absolute or relative file path to the PDF.
        query: Text or keyword to search for (case-insensitive).
        max_matches: Maximum number of match snippets to return (default: 15).
        context_chars: Number of context characters before and after match (default: 150).
    """
    clean_p = _clean_path(file_path)
    if not os.path.isfile(clean_p):
        return f"Error: PDF file not found at '{clean_p}'"

    if not query.strip():
        return "Error: Query string cannot be empty."

    try:
        reader = PdfReader(clean_p)
    except Exception as e:
        return f"Error opening PDF: {e}"

    total_pages = len(reader.pages)
    pattern = re.compile(re.escape(query), re.IGNORECASE)
    matches = []

    for idx, page in enumerate(reader.pages):
        page_num = idx + 1
        try:
            text = page.extract_text() or ""
        except Exception:
            continue

        for m in pattern.finditer(text):
            start = max(0, m.start() - context_chars)
            end = min(len(text), m.end() + context_chars)
            snippet = text[start:end].replace("\n", " ").strip()
            matches.append((page_num, snippet))
            if len(matches) >= max_matches:
                break
        if len(matches) >= max_matches:
            break

    if not matches:
        return f"No matches found for '{query}' across {total_pages} pages."

    result_lines = [f"Found {len(matches)} match(es) for '{query}' in {os.path.basename(clean_p)}:"]
    for page_num, snippet in matches:
        result_lines.append(f"\n[Page {page_num}]: ... {snippet} ...")

    return "\n".join(result_lines)


if __name__ == "__main__":
    mcp.run(transport="stdio")
