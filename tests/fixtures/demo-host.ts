// Unit tests run directly in the test VM. Select the in-memory backend
// before importing any stores, as render tests do through host.params.
import { host } from "nsh";

Object.assign(host.params, { backend: "demo", latency: 0 });
