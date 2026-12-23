# NTFS Bridge

Leia e grave SSDs e HDs em NTFS no Mac e no Windows, com o mesmo app.

- Copie arquivos e pastas nos dois sentidos, arrastando ou pelos botões.
- Crie pastas, renomeie, exclua e ejete.
- No Mac, não instala extensão de kernel nem macFUSE.

## Como funciona

O macOS só lê NTFS. O app solta o drive do macOS e trabalha direto na partição com a biblioteca
[NTFS-3G](https://github.com/tuxera/ntfs-3g), que vai embutida. No Windows, usa o driver do próprio sistema.

```
src/                 Interface: React + TypeScript
  domain/            Regras puras: ordenação, nomes, textos, blocos
  state/             Estado do app (Zustand), sem saber que o Tauri existe
  services/          Porta Gateway e o adaptador do Tauri
  ui/                Componentes
src-tauri/           Casca do app: comandos, sessões abertas, diálogos do sistema
crates/ntfs-core/    Motor: trait Volume e suas duas implementações
  src/raw.rs         NTFS-3G direto na partição (Mac)
  src/native.rs      Driver do sistema (Windows)
  src/ops.rs         Cópias com progresso, cancelamento e conflitos
  csrc/bridge.c      Camada em C sobre a libntfs-3g
```

### Cuidados com os dados

- Cada arquivo é gravado com um nome temporário e só assume o nome final quando está completo. Substituir um
  arquivo nunca apaga o antigo antes da hora.
- Durante uma mudança, o drive fica com a marca "sujo" do NTFS. Se o cabo sair no meio, o Windows oferece a
  verificação e o app abre o drive somente para leitura.
- Drives que o Windows não fechou direito (hibernação, inicialização rápida) abrem somente para leitura.
- O app não roda como administrador. No Mac, quem pede a senha e abre o disco é o `authopen`, da Apple.

### Limites

- Não abre volumes com BitLocker, nem lê arquivos criptografados (EFS) ou compactados pelo CompactOS.
- No Mac, o drive aparece dentro do app, não no Finder, enquanto está aberto.
- Uma cópia por vez. A exclusão é definitiva.

## Instalar

Baixe o instalador em Actions → App → última execução → Artifacts. Ele ainda não é assinado com certificado pago:

- **Mac:** arraste para Aplicativos e abra. Quando o macOS bloquear, vá em Ajustes do Sistema → Privacidade e
  Segurança → Abrir Mesmo Assim.
- **Windows:** no aviso do SmartScreen, clique em Mais informações → Executar assim mesmo.

## Desenvolver

Precisa de Node 22+, Rust e dos [pré-requisitos do Tauri](https://tauri.app/start/prerequisites/).

```sh
npm install
npx tauri dev                 # app em modo de desenvolvimento
npm test                      # testes da interface
cargo test -p ntfs-core       # testes do motor em imagens NTFS
npx tauri build               # instalador para o sistema atual
npx tauri build --debug --no-bundle && npm run e2e   # ponta a ponta (Linux)
```

O workflow **Engine** formata um disco no Windows, grava nele pelo Mac e devolve ao Windows, onde o `chkdsk`
confere o resultado.

## Licença

GPL-2.0-or-later, por incluir a NTFS-3G.
