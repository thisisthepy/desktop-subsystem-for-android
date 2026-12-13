// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// A link-time libcrypto.so naming the functions dsa-fingerprint calls in the platform's
// BoringSSL. Only the names matter: on the device the HAL loads the vendor partition's own
// libcrypto.so. A call missing here fails the link, so the list cannot drift from the code.

void CMAC_CTX_free(void) {}
void CMAC_CTX_new(void) {}
void CMAC_Final(void) {}
void CMAC_Init(void) {}
void CMAC_Update(void) {}
void CRYPTO_memcmp(void) {}
void EVP_aes_256_cbc(void) {}
void EVP_sha256(void) {}
void HMAC(void) {}
void RAND_bytes(void) {}
