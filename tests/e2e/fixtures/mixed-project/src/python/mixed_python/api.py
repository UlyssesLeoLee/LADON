"""FastAPI application for the mixed-language project."""

from __future__ import annotations
from contextlib import asynccontextmanager
from typing import Any, Dict

from fastapi import FastAPI, HTTPException
from fastapi.middleware.cors import CORSMiddleware

from .models import APIConfig, HealthResponse, ProcessingRequest, ProcessingResponse
from .service import ProcessingService


# Global service instance
_service: ProcessingService | None = None


@asynccontextmanager
async def lifespan(app: FastAPI):
    """Application lifespan manager."""
    global _service
    config = APIConfig()
    _service = ProcessingService(config.model_dump())
    yield
    _service = None


def create_app(config: APIConfig | None = None) -> FastAPI:
    """Create and configure the FastAPI application."""
    cfg = config or APIConfig()

    app = FastAPI(
        title="Mixed-Language Project API",
        description="API layer for the mixed-language project",
        version="0.1.0",
        lifespan=lifespan,
    )

    # CORS middleware
    app.add_middleware(
        CORSMiddleware,
        allow_origins=cfg.cors_origins,
        allow_credentials=True,
        allow_methods=["*"],
        allow_headers=["*"],
    )

    @app.get("/health", response_model=HealthResponse)
    async def health_check() -> HealthResponse:
        """Health check endpoint."""
        return HealthResponse(
            status="healthy",
            version="0.1.0",
            components={
                "api": "running",
                "processor": "ready",
            },
        )

    @app.post("/process", response_model=ProcessingResponse)
    async def process_records(request: ProcessingRequest) -> ProcessingResponse:
        """Process a batch of records."""
        global _service
        if _service is None:
            raise HTTPException(status_code=503, detail="Service not initialized")

        try:
            return await _service.process(request)
        except Exception as e:
            raise HTTPException(status_code=500, detail=str(e))

    @app.get("/config")
    async def get_config() -> Dict[str, Any]:
        """Get current configuration."""
        cfg = config or APIConfig()
        return cfg.model_dump()

    return app


# Default app instance for uvicorn
app = create_app()