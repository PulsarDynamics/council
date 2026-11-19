# Council Multimodal Ingestion Sidecar

Optional FastAPI service providing:

- `POST /parse`: Deep layout + OCR parsing for PDFs, DOCX, PPTX, and images via **Docling** (with `pypdf` fallback), returning per-page Markdown and bounding boxes.
- `POST /encode/multivector`: Token-level late-interaction embeddings (`sentence-transformers` v5+ `MultiVectorEncoder`, default `lightonai/Reason-ModernColBERT`) stored in Qdrant under `"colbert"` (`MaxSim` + binary quantization).

## Running

```bash
docker compose --profile multimodal up -d ingest
```

Then configure `.env`:

```env
COUNCIL_INGEST_URL=http://127.0.0.1:8090
COUNCIL_MULTIVECTOR_DIM=128
```

When `COUNCIL_INGEST_URL` is unset, Council runs 100% in Rust using Qdrant hybrid dense + sparse BM25 RRF retrieval with zero Python dependencies.
