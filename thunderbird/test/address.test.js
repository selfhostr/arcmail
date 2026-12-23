import assert from "node:assert/strict";
import { test } from "node:test";
import { chooseAddress, parseAddress } from "../src/lib/address.js";

test("adresses acceptées et refusées", () => {
  assert.equal(parseAddress(" arcmail:8484 ").origin, "http://arcmail:8484");
  assert.equal(parseAddress("https://Mail.Example/").pattern, "https://mail.example/*");
  assert.equal(parseAddress("http://[::1]:8484").pattern, "http://[::1]/*");
  for (const bad of ["", "ftp://x", "http://a:b@x", "http://x/chemin", "http://x/?q=1", "http://x/#a", "a\\b", "x".repeat(600), null]) {
    assert.equal(parseAddress(bad), null, String(bad));
  }
});

test("la stratégie l'emporte, même illisible", () => {
  assert.equal(chooseAddress("http://impose", "http://perso").address.origin, "http://impose");
  assert.deepEqual(chooseAddress("pas une adresse /x", "http://perso"), { address: null, locked: true });
  assert.equal(chooseAddress("  ", "http://perso").locked, false);
});
