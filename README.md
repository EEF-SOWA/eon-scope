# EON SCOPE

**한국어** | [English](README.en.md)

<p align="center"><img src="docs/eon-scope-ui.png" width="800" alt="EON SCOPE 에디터: 24밴드 스펙트럼과 피크 홀드 마커, 하단 단기 라우드니스·트루 피크·스테레오 상관도 미터"></p>

## 다운로드

**[최신 릴리스 다운로드](https://github.com/EEF-SOWA/eon-scope/releases/latest)**

| 플랫폼 | 파일 | 포맷 |
| --- | --- | --- |
| macOS (Apple silicon) | `EON-SCOPE-macOS.zip` | VST3 |
| Windows x64 | `EON-SCOPE-Windows-x64.zip` | VST3 |

설치 방법은 ZIP에 들어 있는 `INSTALL.txt`를 참고하세요. macOS 빌드는 ad-hoc 서명만 되어 있고 공증되지 않아 처음 실행할 때 차단될 수 있습니다.

## 개요

Rust로 작성된 패스스루(pass-through) VST3 애널라이저 플러그인입니다. 트랙의 24밴드 스펙트럼, 단기 라우드니스(short-term loudness), 트루 피크(true peak), 스테레오 상관도(stereo correlation)를 표시하며, 로컬 UDP를 통해 동일한 측정값을 스트리밍하여 같은 컴퓨터의 다른 프로그램이 믹스 상태를 추적할 수 있습니다.

```text
Track in ──┬───────────────────────────────────────────► Track out (untouched)
           └─► 24 band-pass filters + LUFS / dBTP / correlation
                 └─► atomics ─┬─► editor
                              └─► sender thread ─► UDP 127.0.0.1:47123, 10×/s
```

오디오 콜백은 필터 연산과 결과를 atomic에 저장하는 작업만 수행합니다. 메모리 할당, 락(lock), I/O를 수행하지 않으며, UDP 소켓은 별도의 스레드에서 동작합니다. 플러그인은 레이턴시를 추가하지 않습니다.

## 주요 기능

- **24밴드 스펙트럼**: 40 Hz부터 16 kHz까지 로그 간격으로 배치된 24개 밴드를 약 300 ms 스무딩으로 −72 ~ 0 dB 그리드에 표시합니다. 0 dB는 해당 밴드의 풀스케일 사인파 기준입니다. 피크 마커는 1.5초 동안 유지된 뒤 하강합니다.
- **라우드니스**: 약 3초 구간에 대한 K-가중(K-weighted) 레벨 기반 단기(short-term) LUFS를 계산합니다. 게이팅(ungated)이 적용되지 않으며 인증용 미터링이 아닌 믹싱 용도로 설계되었습니다.
- **트루 피크**: 4× 보간(interpolated) dBTP 추정치를 제공합니다. 0 dBTP를 초과하면 **CLIP** 표시등이 켜지며 클릭하기 전까지 유지됩니다.
- **스테레오 상관도**: 약 300 ms 구간의 −1 ~ +1 상관도를 표시합니다. 0 미만에서는 빨간색으로 표시되며 모노 합산 시 레벨 손실이 발생함을 의미합니다. 모노 트랙은 +1로 표시됩니다.
- **UDP 텔레메트리**: 로컬 컴퓨터로만 전송되는 평문(plain-text) 패킷입니다.

*위 스크린샷은 샘플 레벨 데이터를 이용해 플러그인 자체 UI 코드로 렌더링한 결과입니다.*

## 컨트롤

| 컨트롤 | ID | 범위 | 기본값 | 용도 |
|---|---|---|---|---|
| **Slot** | `slot` | `0`–`255` | `0` (Off) | UDP 스트림에서 트랙을 구분합니다. `0`이면 패킷을 전송하지 않습니다. − / + 버튼, 숫자 드래그 또는 클릭 후 직접 입력으로 설정할 수 있습니다. |

옆의 배지는 UDP 대상 상태를 표시합니다. **Active**는 최근 0.5초 이내에 패킷이 전송되었음을 뜻하며, **Idle**은 Slot이 Off이거나 호스트에서 오디오가 실행 중이 아님을 뜻합니다.

여러 트랙을 동시에 추적하려면 각 트랙에 인스턴스를 하나씩 걸고 서로 다른 슬롯 번호를 지정하면 됩니다.

## UDP 패킷

오디오가 실행되는 동안 100 ms마다 `127.0.0.1:47123`으로 공백 하나로 구분된 29개 필드의 ASCII 데이터그램 1개를 전송합니다.

```text
LAS2 <slot> <band 1> … <band 24> <LUFS> <true peak> <correlation>
```

| 필드 | 형식 | 비고 |
|---|---|---|
| `LAS2` | 문자열 | 포맷 이름 및 버전 |
| slot | 정수, `1`–`255` | Slot 파라미터 값 |
| bands 1–24 | dB, 소수점 1자리 | 저역에서 고역 순; *n*번째 밴드의 중심 주파수는 `40 × 400^((n − 1) / 23)` Hz |
| LUFS | 소수점 1자리 | 단기 라우드니스 |
| true peak | dBTP, 소수점 1자리 | 피크 이후 초당 20 dB 속도로 하강 |
| correlation | 소수점 2자리 | `-1.00` ~ `1.00`, 무음 시 `0.00` |

무음 상태는 `-100.0`으로 출력됩니다. 수신되는 패킷을 확인하려면 다음 명령을 실행합니다.

```sh
nc -ul 127.0.0.1 47123
```

UDP는 전송 확인을 보장하지 않으므로, **Active** 상태라고 해서 실제로 수신 중인 프로그램이 있다는 의미는 아닙니다.

## 빌드

최신 Rust 툴체인이 필요하며, macOS에서는 Xcode Command Line Tools도 필요합니다.

```sh
cargo run --release -p xtask -- bundle la_spectrum --release
```

빌드된 플러그인은 `target/bundled/EON SCOPE.vst3`에 생성됩니다. macOS에 설치하려면 다음 명령을 실행합니다.

```sh
cp -R "target/bundled/EON SCOPE.vst3" ~/Library/Audio/Plug-Ins/VST3/
```

이전 이름의 빌드(`LA Spectrum.vst3` 또는 `la_spectrum.vst3`)가 설치되어 있다면 먼저 제거해야 합니다. 모두 동일한 플러그인 ID를 사용하므로 기존 세션은 그대로 유지됩니다.

## 테스트

```sh
cargo test
cargo clippy --all-targets
pluginval --strictness-level 10 --validate "target/bundled/EON SCOPE.vst3"
```

버전 0.1.0은 macOS 15 (Apple silicon) 환경에서 위 세 가지 검사를 모두 통과했습니다. 이 검증은 Windows, Linux 또는 개별 DAW 환경은 포함하지 않습니다.

`cargo test`는 에디터를 렌더링하여 위 스크린샷과 비교하는 테스트도 포함합니다. UI 변경 후 스크린샷을 갱신하려면 `UPDATE_SCREENSHOT=1 cargo test screenshot`을 실행합니다.

## 라이선스

소스 코드는 [ISC license](LICENSE)를 따릅니다.

- **VST3 바이너리**: [NIH-plug](https://github.com/robbert-vdh/nih-plug#licensing)는 GPLv3 라이선스의 VST3 바인딩을 사용하므로, 컴파일된 플러그인을 배포할 경우 GPLv3 조건을 준수해야 합니다.
- **폰트**: [Mona Sans](assets/fonts/MonaSans-OFL.txt)와 [Geist Mono](assets/fonts/Geist-OFL.txt)는 SIL Open Font License 1.1을 따릅니다.
