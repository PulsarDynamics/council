"""Optional Docling + ColBERT late-interaction ingestion sidecar for Council."""

from __future__ import annotations

import importlib.util
import io
import os
import tempfile
from pathlib import Path
from typing import Any

from fastapi import FastAPI, File, HTTPException, UploadFile
from pydantic import BaseModel, Field

MULTIVECTOR_MODEL = os.getenv(
    "MULTIVECTOR_MODEL", "lightonai/Reason-ModernColBERT"
)
MULTIVECTOR_DIM = int(os.getenv("MULTIVECTOR_DIM", "128"))

app = FastAPI(
    title="Council Multimodal Ingestion Sidecar",
    version="0.1.0",
)

_docling_converter: Any | None = None
_mv_encoder: Any | None = None


def _docling_installed() -> bool:
    return importlib.util.find_spec("docling") is not None


def _get_docling_converter() -> Any:
    global _docling_converter
    if _docling_converter is None:
        from docling.document_converter import DocumentConverter

        _docling_converter = DocumentConverter()
    return _docling_converter


def _get_multivector_encoder() -> Any:
    global _mv_encoder
    if _mv_encoder is not None:
        return _mv_encoder

    import sentence_transformers

    if hasattr(sentence_transformers, "MultiVectorEncoder"):
        _mv_encoder = ("multi_vector", sentence_transformers.MultiVectorEncoder(MULTIVECTOR_MODEL))
    else:
        _mv_encoder = ("token_embeddings", sentence_transformers.SentenceTransformer(MULTIVECTOR_MODEL))
    return _mv_encoder


class PageChunk(BaseModel):
    page: int
    text: str
    bbox: list[float] | None = None


class ParsedDocumentResponse(BaseModel):
    title: str
    pages: list[PageChunk]
    markdown: str


class EncodeMultiVectorRequest(BaseModel):
    texts: list[str] = Field(default_factory=list)


class EncodeMultiVectorResponse(BaseModel):
    vectors: list[list[list[float]]]
    dim: int


@app.get("/health")
def health() -> dict[str, Any]:
    return {
        "status": "ok",
        "docling_available": _docling_installed(),
        "multivector_model": MULTIVECTOR_MODEL,
        "multivector_dim": MULTIVECTOR_DIM,
    }


def _parse_with_docling(filename: str, raw: bytes) -> ParsedDocumentResponse:
    suffix = Path(filename).suffix or ".bin"
    with tempfile.NamedTemporaryFile(suffix=suffix, delete=True) as tmp:
        tmp.write(raw)
        tmp.flush()
        result = _get_docling_converter().convert(tmp.name)
        doc = result.document
        full_md = doc.export_to_markdown()

        pages: list[PageChunk] = []
        doc_pages = getattr(doc, "pages", None)
        if isinstance(doc_pages, dict) and doc_pages:
            for page_no in sorted(doc_pages.keys()):
                try:
                    page_md = doc.export_to_markdown(page_no=page_no)
                except TypeError:
                    page_md = ""
                if not page_md.strip():
                    continue
                bbox = _extract_page_bbox(doc, page_no)
                pages.append(PageChunk(page=int(page_no), text=page_md, bbox=bbox))

        if not pages and full_md.strip():
            pages.append(PageChunk(page=1, text=full_md, bbox=None))

        title = Path(filename).stem or filename
        return ParsedDocumentResponse(title=title, pages=pages, markdown=full_md)


def _extract_page_bbox(doc: Any, page_no: Any) -> list[float] | None:
    texts = getattr(doc, "texts", None)
    if not texts:
        return None
    xs0: list[float] = []
    ys0: list[float] = []
    xs1: list[float] = []
    ys1: list[float] = []
    for item in texts:
        for prov in getattr(item, "prov", []) or []:
            if getattr(prov, "page_no", None) == page_no and getattr(prov, "bbox", None):
                bb = prov.bbox
                xs0.append(float(getattr(bb, "l", 0.0)))
                ys0.append(float(getattr(bb, "t", 0.0)))
                xs1.append(float(getattr(bb, "r", 0.0)))
                ys1.append(float(getattr(bb, "b", 0.0)))
    if not xs0:
        return None
    return [min(xs0), min(ys0), max(xs1), max(ys1)]


def _parse_with_pypdf(filename: str, raw: bytes) -> ParsedDocumentResponse:
    from pypdf import PdfReader

    reader = PdfReader(io.BytesIO(raw))
    pages: list[PageChunk] = []
    for idx, page in enumerate(reader.pages, start=1):
        text = (page.extract_text() or "").strip()
        if text:
            pages.append(PageChunk(page=idx, text=text, bbox=None))
    markdown = "\n\n".join(f"<!-- page {p.page} -->\n{p.text}" for p in pages)
    title = Path(filename).stem or filename
    return ParsedDocumentResponse(title=title, pages=pages, markdown=markdown)


@app.post("/parse", response_model=ParsedDocumentResponse)
async def parse_document(file: UploadFile = File(...)) -> ParsedDocumentResponse:
    filename = file.filename or "upload.bin"
    raw = await file.read()
    if not raw:
        raise HTTPException(status_code=400, detail="uploaded file is empty")

    if _docling_installed():
        try:
            return _parse_with_docling(filename, raw)
        except Exception as exc:
            raise HTTPException(status_code=500, detail=f"docling parse failed: {exc}") from exc

    if Path(filename).suffix.lower() == ".pdf" or (file.content_type or "").startswith("application/pdf"):
        try:
            return _parse_with_pypdf(filename, raw)
        except Exception as exc:
            raise HTTPException(status_code=500, detail=f"pypdf fallback failed: {exc}") from exc

    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise HTTPException(
            status_code=415,
            detail="docling is not installed and file is not UTF-8 text",
        ) from exc

    title = Path(filename).stem or filename
    return ParsedDocumentResponse(
        title=title,
        pages=[PageChunk(page=1, text=text, bbox=None)] if text.strip() else [],
        markdown=text,
    )


def _to_nested_list(tensor_or_array: Any) -> list[list[float]]:
    if hasattr(tensor_or_array, "detach"):
        tensor_or_array = tensor_or_array.detach().cpu()
    if hasattr(tensor_or_array, "tolist"):
        return [[float(x) for x in row] for row in tensor_or_array.tolist()]
    return [[float(x) for x in row] for row in tensor_or_array]


@app.post("/encode/multivector", response_model=EncodeMultiVectorResponse)
def encode_multivector(req: EncodeMultiVectorRequest) -> EncodeMultiVectorResponse:
    if not req.texts:
        return EncodeMultiVectorResponse(vectors=[], dim=MULTIVECTOR_DIM)

    mode, encoder = _get_multivector_encoder()
    if mode == "multi_vector":
        raw_vecs = encoder.encode(req.texts)
        vectors = [_to_nested_list(item) for item in raw_vecs]
    else:
        raw_vecs = encoder.encode(req.texts, output_value="token_embeddings")
        vectors = [_to_nested_list(item) for item in raw_vecs]

    inferred_dim = (
        len(vectors[0][0])
        if vectors and vectors[0] and vectors[0][0]
        else MULTIVECTOR_DIM
    )
    return EncodeMultiVectorResponse(vectors=vectors, dim=inferred_dim)
