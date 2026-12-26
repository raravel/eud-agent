# EUD 에이전트 평가

Windows에서 저장소 루트를 기준으로 실행한다. Python 3.11 이상, Rust 개발 환경,
앱에 등록한 euddraft 실행 파일, StarCraft 데이터, 맵 실행 테스트 번들이 필요하다.
실전에서만 앱의 Codex 로그인과 Codex CLI가 필요하다.

## 실행

```powershell
python -B tools/ai-eval/run.py --list
python -B tools/ai-eval/run.py
python -B tools/ai-eval/run.py --check-model
python -B tools/ai-eval/run.py --live dat-marine-hp --model gpt-6.3-astra
```

1. 기본 명령은 모델을 부르지 않는다. 영역별 6개씩 30개 과제의 기준 답안을 새 프로젝트에
   적용하고 euddraft로 빌드한다. DAT 6건은 원시 데이터와 다른 파일을 비교한다.
   나머지 24건은 프로젝트 밖의 테스트로 에뮬레이터에서 행동을 확인한다.
2. `--only sync-local`은 기준 답안 하나를 재검사한다. 전체 통과 기록은 갱신하지 않는다.
3. `--check-model`은 앱의 Codex 프로필로 모델 목록과 Windows 샌드박스 준비 상태를 확인한다.
   모델에 과제는 전송하지 않는다. 샌드박스를 처음 설정할 때 Windows 승인 창이 뜰 수 있다.
   CLI 자동 탐색이 안 되면 `EUD_CODEX_LIVE_EXECUTABLE`에 codex.exe 절대 경로를 지정한다.
4. `--live ID`는 전체 기준 답안 통과 기록과 과제 버전을 확인하고 지정한 과제 한 건만
   Codex로 실행한다. 추가 호출을 원하지 않으면 재실행하지 않는다. 한 번의 작업에서
   모델이 여러 도구를 사용할 수 있다. 다른 모델로 같은 과제를 비교하려면
   `--model 모델ID --compare 이전실전.json`을 함께 사용한다. 자동 재시도는 하지 않는다.
5. 기본 보고서 위치는 `target/ai-eval/`이다. `--output 경로`로 바꾸면 기준 답안과
   실전에서 같은 경로를 사용한다. HTML과 JSON에 기준 답안 결과와 실전 결과를 분리한다.
   하나라도 미통과하면 종료 코드는 0이 아니다.

## 실행 환경과 판정

- `STARCRAFT_PATH` 또는 앱 설정의 설치 위치를 사용한다. 맵은 두 사람용 64×64로
  생성하며 원본 프로젝트를 열지 않는다. 프로젝트와 빌드 배포 경로는 임시 폴더로
  한정한다. 앱의 Codex 프로필과 샌드박스를 사용하므로 새 대화 기록은 남을 수 있다.
- 설치된 SC4J 엔진과 지정 JAR을 `target/ai-eval-runtime`에 준비한다. 이전 러너가 설치된 경우
  `EUD_EVAL_RUNNER`에 검증된 eud-runner.jar 경로를 지정한다. 기본 후보는
  `../sc4j-scr/scr-eud-runner/build/libs/eud-runner.jar`이다. 버전은 `prepare_runtime.py`에 고정한다.
  이 버전의 배포본이 없으면 sc4j-scr 커밋 `fab46b55`의 별도 작업 폴더에서
  `./gradlew --offline :scr-eud-runner:jar`로 빌드한 JAR을 지정할 수 있다.
- 실전은 앱의 Codex 프로덕션 어댑터, ProviderRuntime, EUD MCP 도구와 기본 지침을 쓰는
  단일 foreground 요청이다. 패널, 이전 세션 기억, 후속 추천 및 상태 컴파일은 평가하지 않는다.
  비용, 내부 재시도 등 알 수 없는 수치를 추정하지 않는다. tools는 MCP 완료 기록 범위다.
- DAT 평가에서는 보존 확인용 기존 짐 레이너 시야 변경을 포함한다. 마린 체력은
  10,240에서 20,480으로 바뀌어야 한다. 새 출력 맵의 크기와 SHA-256을 기록한다.
  실전 채점은 모델이 보고한 결과를 신뢰하지 않고 저장된 프로젝트로 다시 빌드한다.
- 실행 과제는 24프레임 간격으로 두 번 기댓값을 검사한다. 카운터 과제는 1, 2, 3 순서로
  증가한 뒤에도 3에서 멈추는지 확인한다. 동기화 과제는 두 클라이언트에서
  확인한다. 실패·멈춤·동기화 불일치는 실패, 시간 초과·미지원·실행 오류는 판정 보류다.
  통과는 지정한 관측 조건에 한하며 실제 게임 전체 동작을 보증하지 않는다.

## 자체 테스트

```powershell
python -B tools/ai-eval/test_eval.py
cargo test -p eud-agent --lib contract_tests::eud_eval
```

새 과제는 `cases.py`에 초기 상태, 사용자 요청, 기준 답안, 판정 기준을 함께 추가한다.
기준 답안과 테스트 스크립트는 모델에게 제공하지 않는다.
