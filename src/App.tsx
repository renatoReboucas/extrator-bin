import { useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import {
  AlertTriangle,
  ArrowLeftRight,
  CheckCircle2,
  FileSearch,
  FolderOpen,
  Info,
  Loader2,
  Play,
  XCircle,
} from "lucide-react";
import { toast } from "sonner";

import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Progress } from "@/components/ui/progress";
import { Toaster } from "@/components/ui/sonner";
import { Switch } from "@/components/ui/switch";

type Mode = "extract" | "pack";

type FileError = {
  file: string;
  message: string;
};

type BatchProgress = {
  processed: number;
  total: number;
  currentFile: string;
  successes: number;
  failed: number;
};

type BatchResult = {
  total: number;
  successes: number;
  failed: number;
  errors: FileError[];
  notes: string[];
  output: string | null;
  bundled: number;
};

const INITIAL_PROGRESS: BatchProgress = {
  processed: 0,
  total: 0,
  currentFile: "",
  successes: 0,
  failed: 0,
};

function plural(n: number, singular: string, pluralForm: string) {
  return n === 1 ? singular : pluralForm;
}

function sameDir(a: string, b: string) {
  const clean = (p: string) => p.replace(/[\\/]+$/, "").toLowerCase();
  return clean(a) === clean(b);
}

type FolderFieldProps = {
  id: string;
  label: string;
  value: string;
  placeholder: string;
  disabled: boolean;
  onPick: () => void;
};

function FolderField({ id, label, value, placeholder, disabled, onPick }: FolderFieldProps) {
  return (
    <div className="grid min-w-0 gap-2">
      <Label htmlFor={id}>{label}</Label>
      <div className="flex min-w-0 flex-col gap-2 sm:flex-row">
        <Input
          id={id}
          readOnly
          value={value}
          placeholder={placeholder}
          title={value || placeholder}
          disabled={disabled}
          className="min-w-0 text-ellipsis"
        />
        <Button
          variant="outline"
          onClick={onPick}
          disabled={disabled}
          className="w-full shrink-0 sm:w-auto"
        >
          <FolderOpen />
          Selecionar
        </Button>
      </div>
    </div>
  );
}

export default function App() {
  const [sourceDir, setSourceDir] = useState("");
  const [destDir, setDestDir] = useState("");
  const [mode, setMode] = useState<Mode>("extract");
  const [ffmpegAvailable, setFfmpegAvailable] = useState<boolean | null>(null);
  const [decodePcm, setDecodePcm] = useState(false);
  const [running, setRunning] = useState(false);
  const [progress, setProgress] = useState<BatchProgress | null>(null);
  const [errors, setErrors] = useState<FileError[]>([]);
  const [notes, setNotes] = useState<string[]>([]);
  const [binFiles, setBinFiles] = useState<string[]>([]);
  const [selectedBins, setSelectedBins] = useState<string[]>([]);
  // Guarda o `.bin` escolhido pelo seletor de arquivos enquanto a pasta é carregada.
  const pendingBinRef = useRef<string | null>(null);

  const isPack = mode === "pack";

  useEffect(() => {
    invoke<boolean>("check_ffmpeg")
      .then(setFfmpegAvailable)
      .catch(() => setFfmpegAvailable(false));
  }, []);

  // Lista os `.bin` da origem (em ordem numérica) para permitir selecionar quais extrair.
  useEffect(() => {
    if (isPack || !sourceDir) {
      pendingBinRef.current = null;
      setBinFiles([]);
      setSelectedBins([]);
      return;
    }
    let cancelado = false;
    invoke<string[]>("list_bin_files", { sourceDir })
      .then((arquivos) => {
        if (cancelado) return;
        setBinFiles(arquivos);
        const preferido = pendingBinRef.current;
        pendingBinRef.current = null;
        const escolhido = preferido
          ? arquivos.find((item) => item.toLowerCase() === preferido.toLowerCase())
          : undefined;
        setSelectedBins(escolhido ? [escolhido] : []);
      })
      .catch(() => {
        if (cancelado) return;
        pendingBinRef.current = null;
        setBinFiles([]);
        setSelectedBins([]);
      });
    return () => {
      cancelado = true;
    };
  }, [sourceDir, isPack]);

  async function pickFolder(title: string): Promise<string | null> {
    try {
      const selected = await open({ directory: true, multiple: false, title });
      return typeof selected === "string" ? selected : null;
    } catch (err) {
      toast.error("Não foi possível abrir o seletor de pastas", {
        description: String(err),
        duration: 10000,
      });
      return null;
    }
  }

  async function handlePick(source: boolean) {
    const title = source ? "Selecione a pasta de origem" : "Selecione a pasta de destino";
    const selected = await pickFolder(title);
    if (!selected) return;
    if (source) {
      pendingBinRef.current = null;
      setSelectedBins([]);
      setSourceDir(selected);
    } else {
      setDestDir(selected);
    }
  }

  async function handlePickBin() {
    let selected: string | null;
    try {
      const escolhido = await open({
        directory: false,
        multiple: false,
        title: "Selecione o arquivo .bin",
        filters: [{ name: "Arquivo .bin", extensions: ["bin"] }],
      });
      selected = typeof escolhido === "string" ? escolhido : null;
    } catch (err) {
      toast.error("Não foi possível abrir o seletor de arquivos", {
        description: String(err),
        duration: 10000,
      });
      return;
    }
    if (!selected) return;

    const idx = Math.max(selected.lastIndexOf("\\"), selected.lastIndexOf("/"));
    const name = idx >= 0 ? selected.slice(idx + 1) : selected;
    const dir = idx > 0 ? selected.slice(0, idx) : "";
    if (!dir || !name.toLowerCase().endsWith(".bin")) {
      toast.error("Selecione um arquivo .bin", {
        description: "O arquivo escolhido não é um .bin válido.",
        duration: 8000,
      });
      return;
    }

    if (dir === sourceDir) {
      try {
        const arquivos = await invoke<string[]>("list_bin_files", { sourceDir });
        const escolhido = arquivos.find((item) => item.toLowerCase() === name.toLowerCase());
        setBinFiles(arquivos);
        setSelectedBins(escolhido ? [escolhido] : []);
      } catch {
        setSelectedBins([name]);
      }
      return;
    }
    pendingBinRef.current = name;
    setSelectedBins([]);
    setSourceDir(dir);
  }

  function toggleBin(name: string, marcado: boolean) {
    setSelectedBins((atuais) => {
      const chave = name.toLowerCase();
      if (marcado) {
        return atuais.some((item) => item.toLowerCase() === chave) ? atuais : [...atuais, name];
      }
      return atuais.filter((item) => item.toLowerCase() !== chave);
    });
  }

  async function handleStart() {
    if (!sourceDir || !destDir) {
      toast.error("Selecione as duas pastas", {
        description: "Informe a pasta de origem e a pasta de destino.",
        duration: 8000,
      });
      return;
    }
    if (sameDir(sourceDir, destDir)) {
      toast.error("Pastas iguais", {
        description: "A pasta de destino precisa ser diferente da pasta de origem.",
        duration: 8000,
      });
      return;
    }

    setRunning(true);
    setErrors([]);
    setNotes([]);
    setProgress(INITIAL_PROGRESS);

    const channel = new Channel<BatchProgress>();
    channel.onmessage = (p) => setProgress(p);

    try {
      const result = await invoke<BatchResult>("process_batch", {
        request: {
          sourceDir,
          destDir,
          mode,
          decodePcm: mode === "extract" ? decodePcm : false,
          selectedFiles: mode === "extract" ? selecionadosNaLista : [],
        },
        onProgress: channel,
      });

      setErrors(result.errors);
      setNotes(result.notes);
      setProgress({
        processed: result.total,
        total: result.total,
        currentFile: "",
        successes: result.successes,
        failed: result.failed,
      });

      if (result.total === 0) {
        toast.warning(
          isPack ? "Nenhum arquivo encontrado" : "Nenhum arquivo .bin encontrado",
          { description: "Verifique a pasta de origem e tente novamente.", duration: 10000 },
        );
      } else if (result.failed === 0) {
        if (isPack) {
          toast.success(
            `${result.bundled} ${plural(result.bundled, "arquivo convertido", "arquivos convertidos")} em ${result.output}`,
            { description: "Extraia o .bin para restaurar os arquivos originais." },
          );
        } else {
          toast.success(
            `${result.successes} ${plural(result.successes, "arquivo processado", "arquivos processados")} com sucesso`,
          );
        }
      } else if (result.successes > 0) {
        toast.warning(`${result.successes} concluídos, ${result.failed} falharam`, {
          description: "Veja os detalhes na lista de erros.",
          duration: 10000,
        });
      } else {
        toast.error(
          isPack
            ? "Falha ao converter para .bin"
            : `${result.failed} ${plural(result.failed, "arquivo falhou", "arquivos falharam")}`,
          { description: "Veja os detalhes na lista de erros.", duration: 10000 },
        );
      }

      for (const note of result.notes) {
        toast.info(note, { duration: 10000 });
      }
    } catch (err) {
      toast.error("Falha ao processar", { description: String(err), duration: 10000 });
      setProgress(null);
    } finally {
      setRunning(false);
    }
  }

  const percent =
    progress && progress.total > 0 ? (progress.processed / progress.total) * 100 : 0;
  const selecionadosNaLista = binFiles.filter((name) =>
    selectedBins.some((item) => item.toLowerCase() === name.toLowerCase()),
  );
  const totalSelecionados = selecionadosNaLista.length;
  const todosSelecionados = binFiles.length > 0 && totalSelecionados === binFiles.length;

  return (
    <main className="mx-auto flex min-h-dvh w-full max-w-3xl flex-col gap-4 p-4 sm:gap-5 sm:p-6">
      <header className="flex items-start gap-3">
        <div className="flex size-10 shrink-0 items-center justify-center rounded-xl bg-primary text-primary-foreground sm:size-11">
          <ArrowLeftRight className="size-5" />
        </div>
        <div className="min-w-0">
          <h1 className="text-lg font-semibold tracking-tight sm:text-xl">Extrator Bin</h1>
          <p className="text-sm text-balance text-muted-foreground">
            Extraia lotes de <code>.bin</code> para o formato original — e converta qualquer arquivo de volta para <code>.bin</code>.
          </p>
        </div>
      </header>

      <Card>
        <CardHeader>
          <CardTitle>Pastas</CardTitle>
          <CardDescription>
            Apenas os arquivos diretamente dentro da pasta de origem são processados (subpastas são ignoradas).
          </CardDescription>
        </CardHeader>
        <CardContent className="grid gap-4">
          <FolderField
            id="source-dir"
            label="Pasta de origem"
            value={sourceDir}
            placeholder={isPack ? "Selecione a pasta com os arquivos" : "Selecione a pasta com os arquivos .bin"}
            disabled={running}
            onPick={() => handlePick(true)}
          />

          {!isPack && (
            <div className="grid min-w-0 gap-2 rounded-lg border p-3 sm:p-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <Label>Arquivos .bin para extrair</Label>
                <div className="flex flex-wrap items-center gap-2">
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() => setSelectedBins([...binFiles])}
                    disabled={running || binFiles.length === 0 || todosSelecionados}
                  >
                    Marcar todos
                  </Button>
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() => setSelectedBins([])}
                    disabled={running || totalSelecionados === 0}
                  >
                    Limpar
                  </Button>
                </div>
              </div>
              <div className="flex min-w-0 flex-col gap-2 sm:flex-row sm:items-start">
                <div className="max-h-48 min-w-0 flex-1 overflow-y-auto rounded-md border">
                  {binFiles.length === 0 ? (
                    <p className="p-3 text-sm text-muted-foreground">
                      Nenhum arquivo .bin encontrado
                    </p>
                  ) : (
                    <ul className="divide-y">
                      {binFiles.map((name, index) => {
                        const marcado = selectedBins.some(
                          (item) => item.toLowerCase() === name.toLowerCase(),
                        );
                        const checkboxId = `bin-file-${index}`;
                        return (
                          <li
                            key={name}
                            className="flex min-w-0 items-start gap-2 p-2.5 hover:bg-muted/50"
                          >
                            <Checkbox
                              id={checkboxId}
                              checked={marcado}
                              onCheckedChange={(checked) => toggleBin(name, checked === true)}
                              disabled={running}
                              className="mt-0.5 shrink-0"
                            />
                            <Label
                              htmlFor={checkboxId}
                              className={`min-w-0 cursor-pointer break-all text-sm font-normal leading-snug ${
                                running ? "cursor-not-allowed opacity-60" : ""
                              }`}
                            >
                              {name}
                            </Label>
                          </li>
                        );
                      })}
                    </ul>
                  )}
                </div>
                <Button
                  type="button"
                  variant="outline"
                  onClick={handlePickBin}
                  disabled={running}
                  className="w-full shrink-0 sm:w-auto"
                >
                  <FileSearch />
                  Escolher .bin…
                </Button>
              </div>
              <p className="text-xs break-words text-muted-foreground">
                {!sourceDir &&
                  "Selecione a pasta de origem ou clique em “Escolher .bin…” para extrair apenas um arquivo. Sem seleção, todos os .bin da pasta são extraídos em lote."}
                {sourceDir && binFiles.length === 0 &&
                  "Nenhum arquivo .bin encontrado diretamente na pasta de origem. Use “Escolher .bin…” para selecionar um arquivo de outra pasta."}
                {sourceDir && binFiles.length === 1 && totalSelecionados === 0 &&
                  "Há apenas 1 arquivo .bin na origem; ele será extraído."}
                {sourceDir && binFiles.length > 1 && totalSelecionados === 0 &&
                  `Nenhum arquivo marcado: os ${binFiles.length} arquivos .bin da origem serão extraídos em lote. Para extrair somente alguns, marque-os na lista acima.`}
                {sourceDir && binFiles.length > 0 && totalSelecionados > 0 && todosSelecionados &&
                  (binFiles.length === 1
                    ? "O arquivo .bin marcado será extraído."
                    : `Todos os ${binFiles.length} arquivos .bin estão marcados e serão extraídos.`)}
                {sourceDir && totalSelecionados > 0 && !todosSelecionados &&
                  `${totalSelecionados} de ${binFiles.length} selecionados — os demais serão ignorados.`}
              </p>
            </div>
          )}

          <FolderField
            id="dest-dir"
            label="Pasta de destino"
            value={destDir}
            placeholder="Selecione a pasta onde os arquivos serão salvos"
            disabled={running}
            onPick={() => handlePick(false)}
          />
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Modo de operação</CardTitle>
          <CardDescription>
            {isPack
              ? "Empacota todos os arquivos da origem em um único .bin reversível, nomeado com o nome da pasta (nomes originais, SHA-256 e compressão automática), em ordem numérica por ID."
              : "Extrai .bin do envelope do app (incluindo lotes com vários arquivos), bancos de voz RIFF/WAVE (ex.: VOICEALL.BIN) e .bin de terceiros reconhecidos por assinatura. Se a origem tiver vários .bin, o padrão é extrair todos em lote; para escolher quais, marque-os na lista “Arquivos .bin para extrair” ou use “Escolher .bin…” para selecionar um arquivo específico."}
          </CardDescription>
        </CardHeader>
        <CardContent className="grid gap-4">
          <div className="flex items-center justify-between gap-3 rounded-lg border p-3 sm:gap-4 sm:p-4">
            <div className="min-w-0">
              <p className="text-sm font-medium">{isPack ? "Converter para .bin" : "Extrair .bin → original"}</p>
              <p className="text-xs text-muted-foreground">
                {isPack ? "Modo inverso ativado — tudo em um único .bin" : "Modo padrão ativado"}
              </p>
            </div>
            <Switch
              checked={isPack}
              onCheckedChange={(checked) => setMode(checked ? "pack" : "extract")}
              disabled={running}
              aria-label="Alternar entre extrair e converter para .bin"
            />
          </div>

          <Alert className="min-w-0">
            <Info />
            <AlertTitle>Limites de tamanho</AlertTitle>
            <AlertDescription className="w-full min-w-0 text-xs break-words">
              <p className={!isPack ? "font-semibold text-foreground" : "opacity-60"}>
                Extrair/descompactar: até 5 GB por arquivo .bin{!isPack ? " (modo atual)." : "."}
              </p>
              <p className={isPack ? "font-semibold text-foreground" : "opacity-60"}>
                Compactar/converter: até 10 GB no total{isPack ? " (modo atual)." : "."}
              </p>
            </AlertDescription>
          </Alert>

          {!isPack && (
            <div className="flex items-start gap-3 rounded-lg border p-3 sm:p-4">
              <Checkbox
                id="decode-pcm"
                checked={decodePcm && ffmpegAvailable === true}
                onCheckedChange={(checked) => setDecodePcm(checked === true)}
                disabled={running || ffmpegAvailable !== true}
                className="mt-0.5"
              />
              <div className="grid min-w-0 gap-1">
                <Label
                  htmlFor="decode-pcm"
                  className={`leading-snug ${ffmpegAvailable === true ? "" : "text-muted-foreground"}`}
                >
                  Decodificar áudio para WAV PCM (via ffmpeg)
                </Label>
                <p className="text-xs break-words text-muted-foreground">
                  {ffmpegAvailable === null && "Verificando se o ffmpeg está disponível…"}
                  {ffmpegAvailable === true &&
                    "Os WAVs ATRAC3+ do banco de voz (ex.: VOICEALL.BIN) serão convertidos para WAV PCM, tocável em qualquer player."}
                  {ffmpegAvailable === false &&
                    "ffmpeg não encontrado no PATH. Os WAVs ATRAC3+ originais serão extraídos sem decodificar. Para habilitar: winget install Gyan.FFmpeg"}
                </p>
              </div>
            </div>
          )}
        </CardContent>
      </Card>

      <Button size="lg" onClick={handleStart} disabled={running} className="w-full">
        {running ? (
          <>
            <Loader2 className="animate-spin" />
            Processando…
          </>
        ) : (
          <>
            <Play />
            Iniciar processamento
          </>
        )}
      </Button>

      {progress && (
        <Card>
          <CardContent className="grid gap-3">
            <div className="flex items-center justify-between gap-2 text-sm">
              <span className="flex items-center gap-2 font-medium">
                {running ? (
                  <Loader2 className="size-4 animate-spin" />
                ) : (
                  <CheckCircle2 className="size-4" />
                )}
                {running ? "Processando" : "Concluído"}
              </span>
              <span className="shrink-0 tabular-nums text-muted-foreground">
                {progress.processed} de {progress.total}
              </span>
            </div>

            <Progress
              value={percent}
              className={running && progress.total === 0 ? "animate-pulse" : ""}
            />

            <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-2 text-xs">
              <span className="min-w-0 flex-1 basis-48 truncate text-muted-foreground">
                {running && progress.currentFile
                  ? `Arquivo atual: ${progress.currentFile}`
                  : running && progress.total === 0
                    ? "Lendo a pasta de origem…"
                    : progress.failed > 0
                      ? "Processamento finalizado com falhas."
                      : "Processamento finalizado."}
              </span>
              <span className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1">
                <span className="flex items-center gap-1 text-emerald-700">
                  <CheckCircle2 className="size-3.5" />
                  {progress.successes} sucesso{progress.successes === 1 ? "" : "s"}
                </span>
                <span className="flex items-center gap-1 text-destructive">
                  <XCircle className="size-3.5" />
                  {progress.failed} erro{progress.failed === 1 ? "" : "s"}
                </span>
              </span>
            </div>
          </CardContent>
        </Card>
      )}

      {notes.length > 0 && (
        <Alert>
          <Info />
          <AlertTitle>Avisos</AlertTitle>
          <AlertDescription className="w-full min-w-0">
            <ul className="list-disc space-y-1 pl-4 text-xs break-words">
              {notes.map((note, index) => (
                <li key={index}>{note}</li>
              ))}
            </ul>
          </AlertDescription>
        </Alert>
      )}

      {errors.length > 0 && (
        <Alert variant="destructive">
          <AlertTriangle />
          <AlertTitle>
            {errors.length} {plural(errors.length, "arquivo com erro", "arquivos com erro")}
          </AlertTitle>
          <AlertDescription className="w-full min-w-0">
            <ul className="max-h-48 w-full space-y-1 overflow-auto pr-2 text-xs break-words">
              {errors.map((error, index) => (
                <li key={index}>
                  <span className="font-mono font-medium break-all">{error.file}</span>: {error.message}
                </li>
              ))}
            </ul>
          </AlertDescription>
        </Alert>
      )}

      <Toaster />
    </main>
  );
}
