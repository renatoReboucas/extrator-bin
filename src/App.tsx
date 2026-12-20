import { useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import {
  AlertTriangle,
  ArrowLeftRight,
  CheckCircle2,
  ChevronDown,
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
  onPickBin?: () => void;
};

function FolderField({
  id,
  label,
  value,
  placeholder,
  disabled,
  onPick,
  onPickBin,
}: FolderFieldProps) {
  const [menuOpen, setMenuOpen] = useState(false);
  const menuRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!menuOpen) return;
    function handlePointerDown(event: PointerEvent) {
      if (menuRef.current && !menuRef.current.contains(event.target as Node)) {
        setMenuOpen(false);
      }
    }
    function handleKeyDown(event: KeyboardEvent) {
      if (event.key === "Escape") setMenuOpen(false);
    }
    document.addEventListener("pointerdown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("pointerdown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [menuOpen]);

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
        {onPickBin ? (
          <div className="relative shrink-0" ref={menuRef}>
            <Button
              type="button"
              variant="outline"
              onClick={() => setMenuOpen((aberto) => !aberto)}
              disabled={disabled}
              aria-haspopup="menu"
              aria-expanded={menuOpen}
              className="w-full sm:w-auto"
            >
              <FolderOpen />
              Selecionar
              <ChevronDown className="size-4 opacity-60" />
            </Button>
            {menuOpen && (
              <div
                role="menu"
                className="absolute right-0 z-20 mt-1 w-full rounded-md border bg-popover p-1 text-popover-foreground shadow-md sm:w-56"
              >
                <button
                  type="button"
                  role="menuitem"
                  className="flex w-full items-center gap-2 rounded-sm px-2 py-1.5 text-left text-sm hover:bg-accent hover:text-accent-foreground"
                  onClick={() => {
                    setMenuOpen(false);
                    onPick();
                  }}
                >
                  <FolderOpen className="size-4" />
                  Selecionar pasta
                </button>
                <button
                  type="button"
                  role="menuitem"
                  className="flex w-full items-center gap-2 rounded-sm px-2 py-1.5 text-left text-sm hover:bg-accent hover:text-accent-foreground"
                  onClick={() => {
                    setMenuOpen(false);
                    onPickBin();
                  }}
                >
                  <FileSearch className="size-4" />
                  Selecionar arquivo .bin
                </button>
              </div>
            )}
          </div>
        ) : (
          <Button
            type="button"
            variant="outline"
            onClick={onPick}
            disabled={disabled}
            className="w-full shrink-0 sm:w-auto"
          >
            <FolderOpen />
            Selecionar
          </Button>
        )}
      </div>
    </div>
  );
}

export default function App() {
  const [sourceDir, setSourceDir] = useState("");
  const [sourceFile, setSourceFile] = useState<string | null>(null);
  const [destDir, setDestDir] = useState("");
  const [mode, setMode] = useState<Mode>("extract");
  const [running, setRunning] = useState(false);
  const [progress, setProgress] = useState<BatchProgress | null>(null);
  const [errors, setErrors] = useState<FileError[]>([]);
  const [notes, setNotes] = useState<string[]>([]);
  const [selectedBins, setSelectedBins] = useState<string[]>([]);

  const isPack = mode === "pack";

  useEffect(() => {
    if (isPack) {
      setSourceFile(null);
      setSelectedBins([]);
    }
  }, [isPack]);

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
      setSourceFile(null);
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

    setSourceFile(selected);
    setSourceDir(dir);
    setSelectedBins([name]);
  }

  async function handleStart() {
    if (!sourceDir || !destDir) {
      toast.error("Selecione origem e destino", {
        description: "Informe a pasta de origem (ou um arquivo .bin) e a pasta de destino.",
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
          decodePcm: false,
          selectedFiles: mode === "extract" ? selectedBins : [],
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
            Selecione uma pasta de origem para extrair todos os .bin em lote, ou escolha um arquivo .bin específico. Apenas arquivos diretamente na pasta são processados (subpastas são ignoradas).
          </CardDescription>
        </CardHeader>
        <CardContent className="grid gap-4">
          <FolderField
            id="source-dir"
            label="Pasta de origem"
            value={sourceFile ?? sourceDir}
            placeholder={isPack ? "Selecione a pasta com os arquivos" : "Selecione a pasta ou um arquivo .bin"}
            disabled={running}
            onPick={() => handlePick(true)}
            onPickBin={isPack ? undefined : handlePickBin}
          />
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
              : "Extrai .bin do envelope do app (incluindo lotes com vários arquivos), bancos de voz RIFF/WAVE (ex.: VOICEALL.BIN) e .bin de terceiros reconhecidos por assinatura. Escolhendo uma pasta de origem, todos os .bin são extraídos em lote; para extrair apenas um arquivo, selecione o .bin diretamente em “Pasta de origem”."}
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
