import {
  protocolIsRegistered,
  registerProtocol,
} from "@wormhole-foundation/sdk-definitions";
import { register as registerDefinitions } from "@wormhole-foundation/sdk-definitions-ntt";
import { _platform } from "@wormhole-foundation/sdk-stellar";
import { StellarNtt } from "./ntt.js";
import { StellarNttWithExecutor } from "./nttWithExecutor.js";

/** Explicitly register Stellar NTT protocols. Idempotent — safe to call multiple times. */
export function register(): void {
  registerDefinitions();
  if (!protocolIsRegistered(_platform, "Ntt")) {
    registerProtocol(_platform, "Ntt", StellarNtt);
  }
  if (!protocolIsRegistered(_platform, "NttWithExecutor")) {
    registerProtocol(_platform, "NttWithExecutor", StellarNttWithExecutor);
  }
}

export * from "./address.js";
export * from "./constants.js";
export * from "./errors.js";
export * from "./messages.js";
export * from "./ntt.js";
export * from "./nttWithExecutor.js";
export * from "./scval-types.js";
export * from "./transceiver.js";
