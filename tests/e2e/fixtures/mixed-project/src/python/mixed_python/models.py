"""Data models for the Python API layer."""

from __future__ import annotations
from typing import Any, Dict, List, Optional
from pydantic import BaseModel, Field


class APIConfig(BaseModel):
    """Configuration for the API service."""
    host: str = "0.0.0.0"
    port: int = 8000
    workers: int = 4
    debug: bool = False
    cors_origins: List[str] = Field(default_factory=lambda: ["*"])


class ProcessingRequest(BaseModel):
    """Request model for processing endpoint."""
    records: List[Dict[str, Any]]
    config: Optional[Dict[str, Any]] = None


class ProcessingResponse(BaseModel):
    """Response model for processing endpoint."""
    processed_count: int
    failed_count: int
    duration_ms: int
    errors: List[str] = Field(default_factory=list)
    output_records: List[Dict[str, Any]] = Field(default_factory=list)

    @property
    def success_rate(self) -> float:
        total = self.processed_count + self.failed_count
        if total == 0:
            return 1.0
        return self.processed_count / total


class HealthResponse(BaseModel):
    """Health check response."""
    status: str = "healthy"
    version: str = "0.1.0"
    components: Dict[str, str] = Field(default_factory=dict)