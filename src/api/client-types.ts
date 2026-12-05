export type { ApiErrorCode, Hello, ApiClient } from "@pacer/view-model/wire/api";
import type { ApiErrorCode, Hello, ApiClient } from "@pacer/view-model/wire/api";

export class ApiError extends Error {
  constructor(public code: ApiErrorCode, message: string, public hint?: string) {
    super(message);
    this.name = "ApiError";
  }
}

