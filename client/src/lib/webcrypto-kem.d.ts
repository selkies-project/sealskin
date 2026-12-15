/**
 * ML-KEM-768 in WebCrypto (the Modern Algorithms in the Web Cryptography API
 * draft), as the engines that have it expose it and the DOM typings do not
 * declare it yet. An engine without the algorithm has no `encapsulateBits`,
 * which the handshake asks for by `typeof` before it offers the mechanism.
 * @module
 */

/** What a key of a key encapsulation mechanism may be used for. */
type KemKeyUsage = 'encapsulateBits' | 'decapsulateBits' | 'encapsulateKey' | 'decapsulateKey';

/** The shared secret an encapsulation agreed on, and the ciphertext that carries it to the key's holder. */
interface EncapsulatedBits {
  sharedKey: ArrayBuffer;
  ciphertext: ArrayBuffer;
}

interface SubtleCrypto {
  encapsulateBits(algorithm: AlgorithmIdentifier, encapsulationKey: CryptoKey): Promise<EncapsulatedBits>;
  decapsulateBits(algorithm: AlgorithmIdentifier, decapsulationKey: CryptoKey, ciphertext: BufferSource): Promise<ArrayBuffer>;
  generateKey(algorithm: { name: 'ML-KEM-768' }, extractable: boolean, keyUsages: readonly KemKeyUsage[]): Promise<CryptoKeyPair>;
  importKey(format: 'raw-public', keyData: BufferSource, algorithm: AlgorithmIdentifier, extractable: boolean, keyUsages: readonly KemKeyUsage[]): Promise<CryptoKey>;
  exportKey(format: 'raw-public', key: CryptoKey): Promise<ArrayBuffer>;
}
