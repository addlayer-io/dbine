import { invoke } from '@tauri-apps/api/core';
import type { AiProviderKind } from './ai';
import type { ObjectRef, VectorSearch, VectorSearchScript } from './types';

// The vector search (src-tauri/src/commands/vector_search.rs) and text →
// vector with the assistant's providers (commands/ai.rs, `ai_embed`).

/** The native query of a search over `object`, written by its driver. The
 *  caller runs it like any other read. */
export const vectorSearchQuery = (connectionId: string, object: ObjectRef, request: VectorSearch) =>
  invoke<VectorSearchScript>('vector_search_query', { args: { connectionId, object, request } });

/** `text` as a vector of the provider's `model`, checked against `dims`. */
export const embedText = (provider: AiProviderKind, model: string, text: string, dims?: number | null) =>
  invoke<number[]>('ai_embed', { args: { provider, model, text, dims: dims ?? null } });

/** The provider's embedding models (the built-in ones with their size and
 *  whether they're downloaded). */
export const embeddingModels = (provider: AiProviderKind) =>
  invoke<{ id: string; detail: string | null }[]>('ai_embed_models', { args: { provider } });
