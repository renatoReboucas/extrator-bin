# Formatos `.bin` suportados

O app trabalha com três caminhos:

1. **Envelopes próprios** — `EXTRBIN2` (lote: **todos os arquivos da origem em um único `.bin`**, usado pelo modo “Converter para `.bin`”) e `EXTRBIN1` (envelope individual, ainda suportado na extração). Restaurados byte a byte na extração.
2. **Banco RIFF/WAVE** — formato do `VOICEALL.BIN` (tabela de offsets + WAVs ATRAC3plus).
3. **Fallback para `.bin` de terceiros** — assinaturas de áudio, `infer` e invólucros de compressão comuns.

---

## 1. Envelopes próprios

Formato próprio, simples e reversível. Todos os inteiros são little-endian e a compressão é sempre `deflate` cru (sem cabeçalho zlib/gzip).

### 1.1 Envelope de lote `EXTRBIN2` (gerado pelo modo “Converter para `.bin`”)

```text
offset  tamanho  campo
0       8        magic = "EXTRBIN2" (ASCII)
8       1        flags: bit 0 = payload comprimido com deflate; demais bits precisam ser 0
9       4        file_count (u32): quantidade de arquivos no lote (>= 1)
13      resto    payload: bloco cru (flags bit 0 = 0) ou deflate (bit 0 = 1) contendo:
                   repetido file_count vezes:
                     name_len   (u16)  tamanho do nome em bytes UTF-8
                     name       (name_len bytes) apenas o nome do arquivo
                     size       (u64)  tamanho do conteúdo em bytes
                     sha256     (32 bytes) SHA-256 do conteúdo
                     data       (size bytes) conteúdo do arquivo
```

- **Um único `.bin`**: o modo “Converter para `.bin`” lista os arquivos do nível superior da origem em **ordem numérica por ID** (ignorando subpastas), lê todos e grava **um só arquivo** no destino chamado `<nome-da-pasta-de-origem>.bin` (ex.: `C:\...\origem` → `origem.bin`; se a pasta for uma raiz sem nome, `arquivos.bin`). Pasta vazia → nenhum `.bin` é criado e a UI avisa “Nenhum arquivo encontrado”. A ordenação usa o primeiro número contínuo do nome sem a extensão (ex.: `1.wav`, `2.wav`, `003.wav`, `10.wav`, `VOICEALL_002.wav`), em `u64` crescente; nomes sem número ficam ao final em ordem alfabética e empates usam o nome completo em minúsculas. IDs duplicados ou lacunas na sequência geram avisos em `notes`, sem bloquear.
- **Limite para compactar**: antes de ler os arquivos, a soma dos tamanhos do nível superior é conferida contra **10 GB** (`MAX_PACK_BYTES`). Se ultrapassar, o processamento é abortado com erro claro e nenhum `.bin` é gerado.
- **Colisão**: se `origem.bin` já existir no destino, grava `origem (1).bin`, `origem (2).bin` etc.
- **Compressão automática**: o bloco inteiro (cabeçalho dos registros + conteúdos) é comprimido com `deflate` (nível padrão do `flate2`) e só é usado se ficar **menor** que o bloco cru. Por isso um lote só de arquivos já comprimidos (JPG, MP3, WAV ATRAC3+) fica com `flags = 0`; um lote com textos tende a ficar bem menor.
- **Extração**: cada registro vira um arquivo na pasta destino, na ordem em que está no lote; cada arquivo conta como um item no progresso (`total` = `file_count`). Se o `.bin` não puder ser aberto (truncado, corrompido, flags inválidas), conta como **uma única falha** (o total do progresso é ajustado).
- **Validação na extração**:
  - arquivo curto demais, flags desconhecidas, `file_count = 0` ou contagem divergente do conteúdo → erro;
  - na descompressão, o payload (cru ou descompactado) é limitado a **5 GB** (`MAX_UNPACK_BYTES`, proteção contra bomba de descompressão);
  - antes de extrair, o tamanho do `.bin` também é conferido contra **5 GB** em `batch.rs` (o lote é abortado com erro claro citando o arquivo);
  - cada registro precisa caber no payload (senão “envelope truncado”), nome precisa ser UTF-8 válido e passar por `sanitize_name`;
  - `SHA-256(data) != sha256` de qualquer arquivo → erro “arquivo corrompido ou adulterado” com o nome do arquivo;
  - sobras de bytes ao final do payload → erro.
- **Nomes**: ao empacotar e ao desempacotar, `sanitize_name` converte `\` em `/`, mantém só o trecho após a última `/`, substitui caracteres de controle e `<>:"|?*` por `_`, remove pontos/espaços finais e rejeita nomes vazios, `.` ou `..`. Assim um envelope malicioso não escreve fora da pasta de destino.
- **Colisão na extração**: se o nome já existir no destino, grava `foto (1).jpg`, `foto (2).jpg` etc.

### 1.2 Envelope individual `EXTRBIN1` (compatibilidade)

```text
offset  tamanho  campo
0       8        magic = "EXTRBIN1" (ASCII)
8       1        flags: bit 0 = payload comprimido com deflate; demais bits precisam ser 0
9       2        name_len (u16): tamanho do nome original em bytes UTF-8
11      name_len original_name: apenas o nome do arquivo (sem diretórios), UTF-8
...     8        original_size (u64): tamanho do conteúdo original em bytes
...     32       sha256: SHA-256 do conteúdo original
...     resto    payload: conteúdo original cru (flags bit 0 = 0) ou deflate (bit 0 = 1)
```

- Ainda é reconhecido e extraído (1 arquivo, `total = 1`), mas o app não o gera mais no modo de conversão — versões atuais usam sempre o lote `EXTRBIN2`.
- Validação: arquivo curto demais, magic errado, flags desconhecidas, cabeçalho/`name_len` truncado, nome inválido, `original_size` acima de **5 GB** (`MAX_UNPACK_BYTES`), descompressão limitada a `original_size + 1` bytes, `data.len() != original_size` e `SHA-256` divergente → erro.

Exemplo de envelope individual sem compressão:

```text
45 58 54 52 42 49 4e 31   "EXTRBIN1"
00                        flags = 0
09 00                     name_len = 9
6e 6f 74 61 2e 74 78 74   "nota.txt"
...                       original_size (u64 LE)
...                       sha256 (32 bytes)
...                       conteúdo original
```

## 2. Banco RIFF/WAVE (`VOICEALL.BIN` e similares)

O `VOICEALL.BIN` analisado (9.986.048 bytes) tem esta estrutura:

```text
0x000000 ┌─────────────────────────────────────────────┐
         │ tabela de offsets: 312 × u32 LE (1248 bytes) │  cada valor = offset de um WAV
0x0004E0 ├─────────────────────────────────────────────┤
         │ padding / área não referenciada              │
0x0E5000 │ WAV #1  "RIFF" size "WAVE" fmt/fact/data ... │  alinhado em 0x800
         │ padding de zeros                             │
0x088000 │ WAV #2 ...                                   │
         │ ...                                          │
         └─────────────────────────────────────────────┘
```

- **Detecção** (`audio_bank::detect`): lê `u32 LE` do início enquanto o valor apontar para um `RIFF....WAVE` dentro do arquivo. Exige pelo menos 2 entradas consecutivas válidas e que todos os offsets fiquem depois da própria tabela. Para no primeiro valor que não aponta para um WAV.
- **Deduplicação**: offsets repetidos viram um único item. No `VOICEALL.BIN` são 312 entradas → **259 WAVs únicos** (ex.: `0x17E800` aparece 37 vezes, provavelmente um som compartilhado). Os offsets são ordenados em ordem crescente.
- **Recorte de cada WAV** (`audio_bank::wav_slice`): `tamanho = 8 + u32_le(offset + 4)` (tamanho RIFF + 8 bytes de `RIFF`/`size`), recortando exatamente o arquivo embutido, sem o padding.
- **Conteúdo dos WAVs**: `WAVE_FORMAT_EXTENSIBLE` (`fmt` tag `0xFFFE`), 44,1 kHz, 253 mono e 6 estéreo, `blockAlign` 376, `avgBytesPerSec` 8096, com chunks `fmt `, `fact` e `data`; GUID `E923AABF-CB58-4471-A119-FFFA01E4CE62` = **ATRAC3plus** (Sony). Duração total ≈ 19,6 min (0,317 s a 23,41 s por voz).
- **Nomes de saída**: `<nome-do-bin-sem-extensão>_NNN.wav`, numerados a partir de `001` na ordem crescente de offset (ex.: `VOICEALL_001.wav` … `VOICEALL_259.wav`). Cada WAV conta como um item no progresso.
- **Decodificação opcional para WAV PCM**: o backend mantém a opção via `decodePcm: true`, mas a UI atual não exibe a caixa e envia `decodePcm: false`. Quando habilitada e com `ffmpeg` no PATH, cada WAV é gravado num temporário e convertido com:

  ```text
  ffmpeg -v error -y -i <temporario.wav> -vn -c:a pcm_s16le -f wav <saida.wav>
  ```

  O `ffmpeg` lê ATRAC3plus via decodificador interno (via libavcodec/atrac3plus); a saída é WAV PCM 16 bits, tocável em qualquer player. Se o `ffmpeg` não for encontrado na hora do processamento, o lote continua extraindo os WAVs originais e registra um aviso em `notes`.
- **ATRAC3+ sem ffmpeg**: os WAVs originais podem ser reproduzidos por players com suporte a ATRAC3plus/vgmstream (ex.: foobar2000 com plugin, vgmstream-cli) ou convertidos depois com o próprio ffmpeg.

## 3. Fallback para `.bin` de terceiros

Usado quando o arquivo não é envelope nem banco RIFF/WAVE. A ordem de tentativa é:

1. **Assinaturas manuais de áudio** (bytes iniciais):
   - MP3 sem ID3: frame sync `FF Ex/Fx` com versão, layer, bitrate e sample rate válidos;
   - AAC ADTS: `FF F1` / `FF F9` (`(b0 & 0xF6) == 0xF0`);
   - AMR: `#!AMR\n` ou `#!AMR-WB\n`;
   - MIDI: `MThd`;
   - AIFF: `FORM....AIFF` / `AIFC`;
   - FLAC: `fLaC`; OGG: `OggS`; WAV: `RIFF....WAVE`;
   - MP4/M4A: `....ftypM4A ` / `M4B `; WMA/ASF: GUID `3026B2758E66CF11A6D900AA0062CE6C`.
2. **`infer` restrito a áudio** (ex.: MP3 com ID3).
3. **Invólucros de compressão comuns** — descompacta e refaz a detecção (até 2 níveis de aninhamento, limite de **5 GB**, saída vazia é descartada):
   - gzip (`1F 8B`), zlib (CM=8 e cabeçalho múltiplo de 31), zip (`PK\x03\x04`, usa o primeiro arquivo não-pasta), bzip2 (`BZh`), xz (`FD 37 7A 58 5A 00`).
4. **`infer` geral** (imagens, documentos etc.), **exceto** MIME de arquivo compactado — se um gzip/zip/bzip2/xz não pôde ser descompactado até algo reconhecido, o arquivo é tratado como desconhecido em vez de ser salvo como se fosse o conteúdo original.
5. **Desconhecido** → erro do item com os 16 primeiros bytes em hexadecimal (ex.: `formato não reconhecido (início em hex: 00 01 02 ...)`), e o lote continua nos demais arquivos.

Mapeamento de extensão para áudio: `audio/mpeg` → `mp3`, `audio/wav` → `wav`, `audio/ogg` → `ogg`, `audio/flac` → `flac`, `audio/mp4` → `m4a`, `audio/aac` → `aac`, `audio/aiff` → `aiff`, `audio/amr` → `amr`, `audio/midi` → `mid`, `audio/opus` → `opus`, `audio/basic` → `au`, `audio/x-ms-wma` → `wma`; demais tipos usam a extensão informada pelo `infer`.

O nome de saída é `<nome-sem-extensão>.<extensão detectada>` (ex.: `musica.bin` → `musica.mp3`). Se o arquivo original for um `.bin` sem outra extensão no nome, o resultado é `musica.mp3`; para `voz.bin.bin` seria `voz.bin.mp3`.

---

## Crates Rust utilizados

| Crate | Uso |
| --- | --- |
| `tauri` 2 + `tauri-build` 2 | framework desktop, IPC, `Channel` de progresso |
| `tauri-plugin-dialog` 2 | diálogo nativo de seleção de pasta ou de arquivo `.bin` |
| `serde` / `serde_json` | serialização de `BatchRequest`/`BatchProgress`/`BatchResult` |
| `anyhow` | erros com contexto (`{erro:#}` mostra a cadeia completa) |
| `flate2` | deflate do envelope e descompressão gzip/zlib no fallback |
| `sha2` | SHA-256 de integridade do envelope |
| `infer` | detecção de tipos por magic bytes |
| `zip` (deflate), `bzip2`, `xz2` | descompactação dos invólucros no fallback |
| `tempfile` (dev) | pastas temporárias nos testes |

## Decisões e limites

- **Somente nível superior**: a listagem usa `read_dir` sem recursão; subpastas são ignoradas.
- **Ordenação numérica por ID**: `list_files` (usada no `Pack`, no `Extract` e por `list_bin_files`) ordena pelo primeiro número contínuo do nome sem a extensão (`u64` crescente, com ou sem zeros à esquerda); arquivos sem número ficam ao final em ordem alfabética e empates usam o nome completo em minúsculas. A ordem é preservada nos registros do `EXTRBIN2` e na lista de arquivos processados.
- **Seleção de um `.bin` ou da pasta**: no modo de extração, o botão “Selecionar” de “Pasta de origem” abre um menu com “Selecionar pasta” (processa todos os `.bin` em lote) e “Selecionar arquivo .bin” (abre o seletor nativo filtrado por `.bin`, mostra o caminho no campo e envia `selectedFiles: [nome]`, extraindo apenas esse arquivo). O backend valida todos os nomes (nome simples, extensão `.bin`, existentes na origem), deduplica sem diferenciar maiúsculas/minúsculas e aborta tudo se algum for inválido ou inexistente. A UI não exibe mais checkboxes nem bloco separado de arquivos `.bin`; no modo `pack`, a origem sempre usa a pasta com todos os arquivos.
- **Sem sobrescrita**: `unique_path` testa a existência e acrescenta ` (n)` antes da extensão (até 9999).
- **Modo inverso só com envelope**: converter arquivos para `.bin` não reconstrói o banco RIFF/WAVE original; a ida e volta garantida é `pasta com arquivos → <pasta>.bin → arquivos originais` (todos byte a byte, conferidos por SHA-256).
- **Limites de tamanho**: **5 GB para descompactar/extrair** (`MAX_UNPACK_BYTES`: fallback, `EXTRBIN1`, payload do `EXTRBIN2` e tamanho de cada `.bin` antes da extração) e **10 GB para compactar/converter** (`MAX_PACK_BYTES`: soma dos arquivos da origem antes de ler). Na UI, um `Alert` “Limites de tamanho” no card de modo mostra os dois limites e destaca o do modo selecionado no `Switch`, com quebra de linha para telas de até 360 px.
- **Limites de memória**: arquivos são lidos inteiros em memória no lote (adequado a lotes de áudio/documentos); a descompressão do fallback, do envelope individual e do lote é limitada a 5 GB.
