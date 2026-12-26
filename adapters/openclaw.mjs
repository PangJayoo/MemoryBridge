import { definePluginEntry } from "openclaw/plugin-sdk/plugin-entry";
import { register } from "./openclaw-handler.mjs";
export default definePluginEntry({
  id: "memorybridge",
  name: "MemoryBridge",
  description: "Add project-scoped local facts to private owner requests.",
  register,
});
