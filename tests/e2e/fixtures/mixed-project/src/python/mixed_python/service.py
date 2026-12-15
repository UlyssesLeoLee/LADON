"""Processing service for the Python API layer."""

from __future__ import annotations
import asyncio
import time
from typing import Any, Dict, List

from .models import ProcessingRequest, ProcessingResponse


class ProcessingService:
    """Service for processing data records via the API."""

    def __init__(self, config: Dict[str, Any] | None = None):
        self.config = config or {}
        self.batch_size = self.config.get("batch_size", 1000)
        self.max_workers = self.config.get("workers", 4)

    async def process(self, request: ProcessingRequest) -> ProcessingResponse:
        """Process a batch of records."""
        start_time = time.perf_counter()
        errors = []
        output_records = []
        processed = 0
        failed = 0

        # Process in batches
        for i in range(0, len(request.records), self.batch_size):
            batch = request.records[i:i + self.batch_size]

            # Simulate async processing with worker pool
            tasks = [self._process_record(record) for record in batch]
            results = await asyncio.gather(*tasks, return_exceptions=True)

            for record, result in zip(batch, results):
                if isinstance(result, Exception):
                    errors.append(f"Record {record.get('id', 'unknown')}: {result}")
                    failed += 1
                else:
                    output_records.append(result)
                    processed += 1

        duration_ms = int((time.perf_counter() - start_time) * 1000)

        return ProcessingResponse(
            processed_count=processed,
            failed_count=failed,
            duration_ms=duration_ms,
            errors=errors,
            output_records=output_records,
        )

    async def _process_record(self, record: Dict[str, Any]) -> Dict[str, Any]:
        """Process a single record."""
        # Simulate I/O or CPU work
        await asyncio.sleep(0.001)

        # Enrich the record
        result = record.copy()
        result["processed"] = True
        result["processor"] = "python-api"
        result["version"] = "0.1.0"

        # Add enrichment based on source
        if "source" in record:
            result["enriched"] = True
            result["source_type"] = record["source"]

        return result