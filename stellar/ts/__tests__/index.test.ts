import {
  getProtocolInitializer,
  protocolIsRegistered,
} from "@wormhole-foundation/sdk-definitions";
import { _platform } from "@wormhole-foundation/sdk-stellar";
import { StellarNtt, StellarNttWithExecutor, register } from "../src/index.js";

// Importing the barrel must not register anything: since SDK 5 registration is
// an explicit call, the same on every platform.
it("registers nothing on import", () => {
  expect(protocolIsRegistered(_platform, "Ntt")).toBe(false);
  expect(protocolIsRegistered(_platform, "NttWithExecutor")).toBe(false);
});

// `register` is called twice because consumers and other packages may each
// call it; a second call must not throw on the already-registered protocols.
it("registers both protocols under the Stellar platform", () => {
  register();
  register();
  expect(getProtocolInitializer(_platform, "Ntt")).toBe(StellarNtt);
  expect(getProtocolInitializer(_platform, "NttWithExecutor")).toBe(
    StellarNttWithExecutor
  );
});
