# NTFS Bridge

Leia e grave SSDs e HDs em NTFS no Mac e no Windows, com o mesmo app.

- Copie arquivos e pastas nos dois sentidos, arrastando ou pelos botões.
- Crie pastas, renomeie, exclua e ejete.
- Arraste, solte e edite direto pelo Finder ou pelo Explorador de Arquivos.
- No Mac, não instala extensão de kernel nem macFUSE.

## Como funciona

O macOS só lê NTFS. O app solta o drive do macOS e trabalha direto na partição com a biblioteca
[NTFS-3G](https://github.com/tuxera/ntfs-3g), que vai embutida. No Windows, usa o driver do próprio sistema.

Para o drive aparecer no Finder, o app serve o conteúdo dele por NFS só para o próprio Mac (`127.0.0.1`), e o cliente
NFS do macOS o monta em `~/NTFS Bridge/<nome do drive>`. Na barra lateral do Finder ele aparece com o nome do drive. O drive fica lá enquanto o app estiver aberto. Fechar a janela
não encerra o app; Cmd+Q encerra e devolve o drive ao macOS.

```
src/                 Interface: React + TypeScript
  domain/            Regras puras: ordenação, nomes, textos, blocos
  state/             Estado do app (Zustand), sem saber que o Tauri existe
  services/          Porta Gateway e o adaptador do Tauri
  ui/                Componentes
src-tauri/           Casca do app: comandos, sessões abertas, diálogos do sistema
crates/ntfs-core/    Motor: trait Volume e suas duas implementações
  src/raw.rs         NTFS-3G direto na partição (Mac)
  src/nfs.rs         Servidor NFS local que o Finder usa (Mac)
  src/mount.rs       Montagem no Finder, ejeção e desmontagem (Mac)
  src/native.rs      Driver do sistema (Windows)
  src/ops.rs         Cópias com progresso, cancelamento e conflitos
  csrc/bridge.c      Camada em C sobre a libntfs-3g
  csrc/blocks.c      Memória entre a libntfs-3g e o drive: junta gravações e lê adiante
```

### Cuidados com os dados

- Cada arquivo é gravado com um nome temporário e só assume o nome final quando está completo. Substituir um
  arquivo nunca apaga o antigo antes da hora.
- Durante uma mudança, o drive fica com a marca "sujo" do NTFS. Se o cabo sair no meio, o Windows oferece a
  verificação e o app abre o drive somente para leitura.
- No Mac, o app junta as mudanças na memória e grava tudo de uma vez, o que é mais rápido e gasta menos o drive. Tudo
  está salvo mais ou menos um segundo depois da última mudança e, em uma cópia longa, a cada 5 segundos. Se antes
  disso o cabo sair, a energia faltar ou o Mac travar, os últimos 5 segundos podem se perder, mesmo que o Finder já
  mostre a cópia como pronta. Se só o app fechar de repente, os arquivos que o Finder terminou de copiar ficam no
  drive. Ejete antes de tirar o cabo: ao ejetar, o app grava na hora o que falta.
- O que já estava salvo continua no drive, com uma exceção: um arquivo que estava crescendo na hora do corte pode
  perder o que já tinha, se for menor que 1 KB ou terminar em um trecho nunca gravado, e se o drive tiver gravado fora
  de ordem. Além disso, se o corte acontecer enquanto uma pasta muda, alguns nomes dela podem sumir da lista, e um
  arquivo recém-renomeado pode não abrir, até o Windows fazer a verificação.
- Se o drive se recusar a salvar o que já recebeu, o app para de usá-lo na mesma hora, até ele ser aberto de novo, e
  avisa que os últimos arquivos podem estar incompletos. O drive continua com a marca "sujo". Se isso acontecer enquanto
  só o Finder usa o drive, a janela do app aparece sozinha com o aviso e o nome do drive. Ao ejetar pelo Finder, vale o
  aviso do app, porque o Finder já terá mostrado o drive como ejetado.
- No Mac, um drive só abre em um NTFS Bridge por vez, mesmo com duas contas de usuário em uso.
- Drives que o Windows não fechou direito (hibernação, inicialização rápida) abrem somente para leitura.
- O app não roda como administrador. No Mac, quem pede a senha e abre o disco é o `authopen`, da Apple.

### Limites

- Não abre volumes com BitLocker, nem lê arquivos criptografados (EFS) ou compactados pelo CompactOS.
- No Mac, o drive só fica gravável no Finder com o app aberto, e aparece como disco de rede.
- Pelo Finder não dá para criar links simbólicos no drive, nem copiar programas que os contêm. Marcadores (tags) e
  outros atributos do Mac ficam em arquivos `._nome`, ocultos no Windows.
- Uma cópia por vez dentro do app. A exclusão é definitiva, também pelo Finder.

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
