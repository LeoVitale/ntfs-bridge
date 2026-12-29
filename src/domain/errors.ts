import type { AppError } from "./types";

export function toAppError(e: unknown): AppError {
  if (e && typeof e === "object" && "code" in e) {
    const { code, detail } = e as Partial<AppError>;
    return { code: String(code), detail: String(detail ?? "") };
  }
  return { code: "io", detail: String(e) };
}

/**
 * What happened and what to do about it. Several drives may be connected, so
 * it says which one if the name is known, even if that is empty.
 */
export function explain({ code, detail }: AppError, name?: string): string {
  const drive = name === undefined ? "drive" : name ? `drive “${name}”` : "drive sem nome";
  switch (code) {
    case "denied":
      return "O acesso foi negado. Tente de novo e autorize com a senha de administrador do computador.";
    case "busy":
      return `Outro programa está usando o ${drive}. Feche os arquivos abertos nele e tente de novo.`;
    case "open_elsewhere":
      return "Este drive já está aberto em outro NTFS Bridge neste Mac, talvez na conta de outra pessoa. Ejete o drive por lá e tente de novo.";
    case "bitlocker":
      return "Este drive está protegido com BitLocker. Desative a proteção no Windows para usá-lo aqui.";
    case "not_ntfs":
      return "Este drive não está no formato NTFS ou está danificado. Verifique-o com o chkdsk no Windows.";
    case "disconnected":
    case "not_open":
      return `O ${drive} foi desconectado. Conecte-o de novo para continuar.`;
    case "unsaved":
      return `O ${drive} parou de responder antes de terminar de gravar. Os últimos arquivos podem estar incompletos, então não apague os originais. Desconecte o cabo desse drive, conecte de novo e confira esses arquivos.`;
    case "no_space":
      return "Não há espaço suficiente no destino. Libere espaço ou copie menos arquivos.";
    case "read_only":
      return "O drive está somente leitura.";
    case "not_found":
      return "O item não existe mais. A lista foi atualizada.";
    case "exists":
      return "Já existe um item com esse nome aqui.";
    case "bad_name":
      return "O Windows não aceita esse nome de arquivo. Renomeie e tente de novo.";
    case "special_file":
      return "Este item é um atalho do sistema ou um arquivo compactado pelo Windows e só pode ser aberto lá.";
    case "wrong_kind":
      return `Já existe um item de outro tipo com o nome “${detail}”. Renomeie um dos dois.`;
    case "into_itself":
      return "Uma pasta não pode ser movida para dentro dela mesma.";
    case "transfer_running":
      return "Espere a cópia atual terminar, ou cancele-a.";
    default:
      return `Algo falhou ao acessar o disco. Detalhe: ${detail || code}`;
  }
}

export interface ReadOnlyNotice {
  text: string;
  canForce: boolean;
}

export function explainReadOnly(reason: string | null): ReadOnlyNotice {
  switch (reason) {
    case "hibernated":
      return {
        text: "O Windows não terminou de usar este drive. Conecte-o ao Windows e ejete por lá, ou desligue o PC segurando Shift.",
        canForce: false,
      };
    case "unclean":
      return {
        text: "Este drive foi removido sem ejetar. O mais seguro é verificá-lo no Windows antes de gravar.",
        canForce: true,
      };
    default:
      return { text: "Você pode abrir e copiar os arquivos, mas não alterar o drive.", canForce: false };
  }
}
