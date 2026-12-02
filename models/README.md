# Naming model

This directory stores the model parts that the AI release archives
(`BAKA-ai.exe` and `BAKA-dev-ai.exe`) embed for readable local names. The model
is a Q4_K_M GGUF conversion of
[SmolLM2-360M-Instruct](https://huggingface.co/HuggingFaceTB/SmolLM2-360M-Instruct),
licensed under the Apache License 2.0 (see [LICENSE](LICENSE)). The normal and
developer archives contain no model.

## Why it is split

GitHub rejects files larger than 100 MiB. The 270,590,880-byte GGUF is stored as
six equal parts of 45,098,480 bytes. `parts.txt` lists them in concatenation
order. The release workflow does not need the loose file: an AI release build
embeds the reassembled model through `crates/baka-rename/build.rs`.

## Reassemble

```powershell
.\scripts\join-model.ps1
```

The script writes
`models/smollm2-360m-instruct-q4_k_m.gguf` and verifies every part plus the final
SHA-256. The full file is ignored by git; only the parts are tracked.

An AI build assembles the parts itself, so the loose file is not needed:

```powershell
cargo build --release -p baka-cli --features slm-embedded
.\target\release\BAKA.exe deobfuscate script.lua   # naming is on by default
.\target\release\BAKA.exe deobfuscate script.lua --no-slm
```

To use the reassembled file with a plain `slm` build instead:

```powershell
cargo build --release -p baka-cli --features slm
.\target\release\BAKA.exe deobfuscate script.lua `
  --slm-model .\models\smollm2-360m-instruct-q4_k_m.gguf
```

## Checksums

Full file:

```text
2fa3f013dcdd7b99f9b237717fa0b12d75bbb89984cc1274be1471a465bac9c2
```

| Part | Bytes | SHA-256 |
| --- | --- | --- |
| `part01` | 45,098,480 | `311d8ce48c09bdadd5941ae723cd8c81d434ed9556729ee1bfdf149459f2ba74` |
| `part02` | 45,098,480 | `f078eb9a729a02a7e24934974cb0bc9b9637bda4888eae7421536bf42eaa0f37` |
| `part03` | 45,098,480 | `835f723b11ef287812d07dccbca4007e4697a16d70e081f38f6d3b69f2ceba08` |
| `part04` | 45,098,480 | `cca96cf0246a9ba229c96eaae7b3c3a97c1949caa00335534612bcd673a8ccec` |
| `part05` | 45,098,480 | `9ac77ee2fd7dedc958ca23532ebde119ee15878926bbb44474fe6a92d0ac72cd` |
| `part06` | 45,098,480 | `a7ba1e86657b62ec26d111656d328180a46b21ea4dd98d0582fe00d7b9025367` |
