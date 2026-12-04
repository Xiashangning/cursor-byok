// extractor_test.go 验证压缩 bundle 的别名解析与现代工厂语法提取行为。
package main

import (
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/jhump/protoreflect/desc/protoparse"
)

func TestGeneratedProtoEndsWithOneNewline(t *testing.T) {
	directory := t.TempDir()
	if err := generateProtoFile("example.v1", nil, nil, nil, directory); err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(filepath.Join(directory, "example_v1.proto"))
	if err != nil {
		t.Fatal(err)
	}
	if !strings.HasSuffix(string(data), "\n") || strings.HasSuffix(string(data), "\n\n") {
		t.Fatalf("unexpected trailing whitespace: %q", data)
	}
}

// TestWebpackExportAliasResolvesMessageType 验证 Webpack 导出别名可解析消息类型。
func TestWebpackExportAliasResolvesMessageType(t *testing.T) {
	const bundle = `
1:(e,t,n)=>{
  n.d(t,{KS:()=>T,_B:()=>r});
  var r;
  class T {}
  T.typeName="agent.v1.AgentClientMessage";
  n.proto3.util.setEnumType(r,"agent.v1.DiagnosticSeverity",[]);
},
2:(e,t,n)=>{
  var r=n(1);
  const Consumer=n.makeMessageType("agent.v1.Consumer",()=>[{no:1,name:"target",kind:"message",T:r.KS}]);
}`

	moduleStarts := buildModuleStarts(bundle)
	messagePos := strings.Index(bundle, "class T")
	enumPos := strings.Index(bundle, "setEnumType")
	if messagePos < 0 || enumPos < 0 {
		t.Fatalf("fixture anchors missing: class T=%d setEnumType=%d", messagePos, enumPos)
	}
	messages := []Message{{
		TypeName:     "agent.v1.AgentClientMessage",
		VarName:      "T",
		InternalName: "T",
		Package:      "agent.v1",
		Pos:          messagePos,
		ModuleStart:  moduleStartForPos(moduleStarts, messagePos),
	}}
	enums := []Enum{{
		TypeName:    "agent.v1.DiagnosticSeverity",
		VarName:     "r",
		Package:     "agent.v1",
		Pos:         enumPos,
		ModuleStart: moduleStartForPos(moduleStarts, enumPos),
	}}

	resolver := newTypeResolver(messages, enums, buildAliasIndex(bundle, moduleStarts), buildWebpackExportAliasIndex(bundle, moduleStarts))
	resolver.moduleImports = buildModuleImportIndex(bundle, moduleStarts)
	typeName, ok := resolver.ResolveTypeName("r.KS", len(bundle)-1, moduleStartForPos(moduleStarts, len(bundle)-1), "agent.v1", "message")
	if !ok {
		t.Fatal("expected webpack export alias to resolve")
	}
	if typeName != "agent.v1.AgentClientMessage" {
		t.Fatalf("resolved r.KS to %q, want agent.v1.AgentClientMessage", typeName)
	}
}

// TestModernFactorySyntaxExtractsInAppAdTypes 验证现代工厂语法的消息/枚举提取。
func TestModernFactorySyntaxExtractsInAppAdTypes(t *testing.T) {
	const bundle = `
42:(e,t,n)=>{
  var HasSeenAdRequest=n.makeMessageType("aiserver.v1.HasSeenAdRequest",()=>[{no:1,name:"ad_id",kind:"scalar",T:9}]),
      HasSeenAdResponse=n.makeMessageType("aiserver.v1.HasSeenAdResponse",()=>[{no:1,name:"has_seen",kind:"scalar",T:8}]),
      MarkAdAsSeenResponse=n.makeMessageType("aiserver.v1.MarkAdAsSeenResponse",[]),
      Placement=n.makeEnum("aiserver.v1.InAppAdPlacement",[{no:0,name:"IN_APP_AD_PLACEMENT_UNSPECIFIED",localName:"UNSPECIFIED"}]);
}`

	moduleStarts := buildModuleStarts(bundle)
	messages := extractMessages(bundle, moduleStarts)
	enums := extractEnums(bundle, moduleStarts)

	if len(messages) != 3 {
		t.Fatalf("extracted %d messages, want 3", len(messages))
	}
	if len(messages[0].Fields) != 1 || messages[0].Fields[0].Name != "ad_id" {
		t.Fatalf("unexpected request fields: %#v", messages[0].Fields)
	}
	if len(enums) != 1 || enums[0].TypeName != "aiserver.v1.InAppAdPlacement" {
		t.Fatalf("unexpected enums: %#v", enums)
	}
}

// TestPureAnnotatedFactoryDeclarations 验证 /*@__PURE__*/ 注释不再阻断工厂声明提取。
// 未压缩构建(如 cursor-resolver 浏览器 bundle)把注释放在 = 与模块路径之间。
func TestPureAnnotatedFactoryDeclarations(t *testing.T) {
	const bundle = `
1:(e,t,n)=>{
  const Req = /*@__PURE__*/ n.proto3.makeMessageType(
    "aiserver.v1.PureReq",
    () => [
      { no: 1, name: "ad_id", kind: "scalar", T: 9 },
    ],
  );
  const Res = /*@__PURE__*/ n.proto3.makeMessageType("aiserver.v1.PureRes", []);
  const Role = /*@__PURE__*/ n.proto3.makeEnum(
    "aiserver.v1.PureRole",
    [
      {no: 0, name: "PURE_ROLE_UNSPECIFIED", localName: "UNSPECIFIED"},
    ],
  );
}`

	moduleStarts := buildModuleStarts(bundle)
	messages := extractMessages(bundle, moduleStarts)
	enums := extractEnums(bundle, moduleStarts)

	if len(messages) != 2 {
		t.Fatalf("extracted %d messages, want 2", len(messages))
	}
	if messages[0].TypeName != "aiserver.v1.PureReq" || len(messages[0].Fields) != 1 {
		t.Fatalf("unexpected PURE message extraction: %#v", messages[0])
	}
	if messages[1].TypeName != "aiserver.v1.PureRes" || len(messages[1].Fields) != 0 {
		t.Fatalf("unexpected PURE empty message extraction: %#v", messages[1])
	}
	if len(enums) != 1 || enums[0].TypeName != "aiserver.v1.PureRole" || len(enums[0].Values) != 1 {
		t.Fatalf("unexpected PURE enum extraction: %#v", enums)
	}
}

// TestModuleScopeWinsOverPackagePreference 验证模块内同名符号优先于同包其它模块的符号。
// 复现 QueuedFollowup.blob_data:两个不同模块各声明一个 Mn,字段必须绑定本模块的定义。
func TestModuleScopeWinsOverPackagePreference(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
  Mn.runtime=n.proto3,Mn.typeName="internapi.v1.BlobData",Mn.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"blob_id",kind:"scalar",T:12}]);
  Pd.runtime=n.proto3,Pd.typeName="aiserver.v1.QueuedFollowup",Pd.fields=n.proto3.util.newFieldList(()=>[{no:9,name:"blob_data",kind:"message",T:Mn,repeated:!0}]);
},
2:(e,t,n)=>{
  Mn.runtime=n.proto3,Mn.typeName="aiserver.v1.TaskSubagentReturnValue",Mn.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"summary",kind:"scalar",T:9}]);
}`

	moduleStarts := buildModuleStarts(bundle)
	messages := extractMessages(bundle, moduleStarts)
	if len(messages) != 3 {
		t.Fatalf("extracted %d messages, want 3: %#v", len(messages), messages)
	}

	var queued Message
	for _, msg := range messages {
		if msg.TypeName == "aiserver.v1.QueuedFollowup" {
			queued = msg
		}
	}
	if queued.TypeName == "" {
		t.Fatal("QueuedFollowup not extracted")
	}

	resolver := newTypeResolver(messages, nil, buildAliasIndex(bundle, moduleStarts), buildWebpackExportAliasIndex(bundle, moduleStarts))
	resolver.moduleImports = buildModuleImportIndex(bundle, moduleStarts)
	field := queued.Fields[0]
	if field.Name != "blob_data" {
		t.Fatalf("unexpected first field: %#v", field)
	}
	resolved, ok := resolver.ResolveTypeName(field.T.(string), queued.Pos, queued.ModuleStart, queued.Package, "message")
	if !ok {
		t.Fatal("blob_data type did not resolve")
	}
	if resolved != "internapi.v1.BlobData" {
		t.Fatalf("blob_data resolved to %q, want internapi.v1.BlobData (module-local declaration)", resolved)
	}
}

// TestSchemaClassRegexMatchesCompressedDeclaration 验证 schema 类正则捕获类名与基类名。
func TestSchemaClassRegexMatchesCompressedDeclaration(t *testing.T) {
	const bundle = `class xr extends ye{static $p(){return"agent.v1."}static $(){return["Thing|1 id 9"]}}`
	match := schemaClassRe.FindStringSubmatch(bundle)
	if match == nil {
		t.Fatal("schema class regex did not match")
	}
	if match[1] != "" || match[2] != "xr" || match[3] != "ye" {
		t.Fatalf("unexpected schema class match: %#v", match)
	}
}

// TestExtractSchemaRefs 验证 schema 字符串后的引用表达式按顶层逗号切分,保留嵌套调用。
func TestExtractSchemaRefs(t *testing.T) {
	const refsText = `,Alpha,u.kW,(0,enumFactory)(n.proto3,obj)]tail`
	refs := extractSchemaRefs(refsText, 0)
	want := []string{"Alpha", "u.kW", "(0,enumFactory)(n.proto3,obj)"}
	if len(refs) != len(want) {
		t.Fatalf("extracted refs %#v, want %#v", refs, want)
	}
	for i := range want {
		if refs[i] != want[i] {
			t.Fatalf("ref %d = %q, want %q", i, refs[i], want[i])
		}
	}
}

// TestParseSchemaMessageMessageMapAndModifiers 验证 9,#N map 值、oneof、
// optional/repeated 消息 token 与标量 token 均被完整解析。
func TestParseSchemaMessageMessageMapAndModifiers(t *testing.T) {
	const schema = "ConversationState|1 root 9*|10 file_states 9,#0|12 plans 9,#1|" +
		"2 turns #2*|6 summary #3?|16 oneof_field #4 group|17 scalar_map 9,12"
	refs := []string{"FileState", "PlanRegistryEntry", "ConversationTurn", "ConversationSummary", "OneofValue"}

	typeName, fields, problems := parseSchemaMessage("agent.v1.", schema, refs)
	if len(problems) != 0 {
		t.Fatalf("parseSchemaMessage reported problems: %#v", problems)
	}
	if typeName != "agent.v1.ConversationState" {
		t.Fatalf("typeName = %q", typeName)
	}
	if len(fields) != 7 {
		t.Fatalf("parsed %d fields, want 7: %#v", len(fields), fields)
	}

	byName := make(map[string]Field, len(fields))
	for _, field := range fields {
		byName[field.Name] = field
	}

	fileStates := byName["file_states"]
	if fileStates.Kind != "map" || fileStates.MapKey != 9 {
		t.Fatalf("file_states map header = %#v", fileStates)
	}
	if fileStates.MapValueKind != "message" || fileStates.MapValueT != "FileState" {
		t.Fatalf("file_states map value = %#v", fileStates)
	}

	plans := byName["plans"]
	if plans.MapValueKind != "message" || plans.MapValueT != "PlanRegistryEntry" {
		t.Fatalf("plans map value = %#v", plans)
	}

	turns := byName["turns"]
	if turns.Kind != "message" || turns.T != "ConversationTurn" || !turns.Repeated || turns.Opt {
		t.Fatalf("turns token = %#v", turns)
	}

	summary := byName["summary"]
	if summary.Kind != "message" || summary.T != "ConversationSummary" || !summary.Opt || summary.Repeated {
		t.Fatalf("summary token = %#v", summary)
	}

	oneofField := byName["oneof_field"]
	if oneofField.Kind != "message" || oneofField.T != "OneofValue" || oneofField.Oneof != "group" {
		t.Fatalf("oneof token = %#v", oneofField)
	}

	scalarMap := byName["scalar_map"]
	if scalarMap.Kind != "map" || scalarMap.MapValueKind != "scalar" || scalarMap.MapValueT != 12 {
		t.Fatalf("scalar map token = %#v", scalarMap)
	}
}

// TestParseSchemaMessageProblems 表驱动覆盖 schema 字段 token 的各类错误。
// 每个错误逐条返回,同一 schema 中已解析字段必须保留。
func TestParseSchemaMessageProblems(t *testing.T) {
	refs := []string{"FileState"}
	cases := []struct {
		name   string
		schema string
		want   string
	}{
		{"non numeric ref", "Bad|1 keep 9|2 m #x", `field m: unresolved message ref "#x"`},
		{"negative ref", "Bad|1 keep 9|2 m #-1", `field m: unresolved message ref "#-1"`},
		{"bare ref", "Bad|1 keep 9|2 m #", `field m: unresolved message ref "#"`},
		{"out of range map ref", "Bad|1 keep 9|2 m 9,#7", `field m: unresolved map message ref "#7"`},
		{"invalid scalar", "Bad|1 keep 9|2 m z", `field m: invalid scalar type "z"`},
		{"invalid map key", "Bad|1 keep 9|2 m x,#0", `field m: invalid map key "x"`},
		{"invalid map value", "Bad|1 keep 9|2 m 9,z", `field m: invalid map value "z"`},
		{"unparsed token", "Bad|1 keep 9|2m", `unparsed token "2m"`},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			typeName, fields, problems := parseSchemaMessage("agent.v1.", tc.schema, refs)
			if typeName != "agent.v1.Bad" {
				t.Fatalf("typeName = %q, want agent.v1.Bad", typeName)
			}
			if len(fields) != 1 || fields[0].Name != "keep" {
				t.Fatalf("partial fields not preserved: %#v", fields)
			}
			if len(problems) != 1 {
				t.Fatalf("problems = %#v, want 1", problems)
			}
			if !strings.Contains(problems[0], tc.want) {
				t.Fatalf("problem = %q, want substring %q", problems[0], tc.want)
			}
		})
	}
}

// TestExtractMessagesRecordsSchemaParseIssues 验证 caller 层记录诊断并输出 warning,
// 同时保留同一 schema 中已成功解析的字段。
func TestExtractMessagesRecordsSchemaParseIssues(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
class ye extends Object{static $p(){return"agent.v1."}}
class xr extends ye{static $(){return["Bad|1 keep 9|2 m #x",ur]}}
class ur extends ye{static $(){return["Kept|1 name 9"]}}
}`

	preserveExtractorState(t)
	activeModuleStarts = buildModuleStarts(bundle)
	activeDiagnostics = newExtractionDiagnostics()

	var messages []Message
	stderr := captureFileOutput(t, &os.Stderr, func() {
		messages = extractMessages(bundle, activeModuleStarts)
	})

	var bad Message
	for _, message := range messages {
		if message.TypeName == "agent.v1.Bad" {
			bad = message
		}
	}
	if bad.TypeName == "" {
		t.Fatalf("agent.v1.Bad not extracted: %#v", messages)
	}
	if len(bad.Fields) != 1 || bad.Fields[0].Name != "keep" {
		t.Fatalf("partial fields not preserved: %#v", bad.Fields)
	}
	if activeDiagnostics.schemaParseIssues != 1 {
		t.Fatalf("schemaParseIssues = %d, want 1", activeDiagnostics.schemaParseIssues)
	}
	if len(activeDiagnostics.schemaParseSamples) != 1 {
		t.Fatalf("schemaParseSamples = %#v", activeDiagnostics.schemaParseSamples)
	}
	sample := activeDiagnostics.schemaParseSamples[0]
	for _, want := range []string{"agent.v1.Bad", "m", "#x"} {
		if !strings.Contains(sample, want) {
			t.Fatalf("sample %q missing %q", sample, want)
		}
	}
	if !strings.Contains(stderr, "schema parse warning (agent.v1.Bad)") ||
		!strings.Contains(stderr, `unresolved message ref "#x"`) {
		t.Fatalf("unexpected stderr: %q", stderr)
	}
}

// TestDiagnosticsSummaryReportsSchemaParseIssues 验证诊断汇总展示 schema 解析问题,
// 且 strict 校验将其视为失败。
func TestDiagnosticsSummaryReportsSchemaParseIssues(t *testing.T) {
	diag := newExtractionDiagnostics()
	if hasValidationFailure(diag, nil) {
		t.Fatal("empty diagnostics must not fail validation")
	}

	diag.addSchemaParseIssues("agent.v1.Bad", []string{`field m: unresolved message ref "#x"`})
	if !hasValidationFailure(diag, nil) {
		t.Fatal("schema parse issues must fail strict validation")
	}

	stdout := captureFileOutput(t, &os.Stdout, func() {
		printDiagnosticsSummary(diag)
	})
	if !strings.Contains(stdout, "schema_parse_issues=1") {
		t.Fatalf("summary missing schema_parse_issues: %q", stdout)
	}
	if !strings.Contains(stdout, "agent.v1.Bad") || !strings.Contains(stdout, `unresolved message ref "#x"`) {
		t.Fatalf("summary missing schema parse sample: %q", stdout)
	}
}

// TestDuplicateSchemaFieldNumbersRejectedByProtoparse 验证 parseSchemaMessage 不拒绝重复字段号,
// 但渲染结果会被下游 protoparse 拒绝,strict 校验由此捕获。
func TestDuplicateSchemaFieldNumbersRejectedByProtoparse(t *testing.T) {
	_, fields, problems := parseSchemaMessage("agent.v1.", "Dup|1 a 9|1 b 9", nil)
	if len(problems) != 0 {
		t.Fatalf("parseSchemaMessage unexpectedly rejected duplicates: %#v", problems)
	}
	if len(fields) != 2 || fields[0].No != fields[1].No {
		t.Fatalf("duplicate field numbers not preserved: %#v", fields)
	}

	directory := t.TempDir()
	if err := generateProtoFile("agent.v1", []Message{{
		TypeName:  "agent.v1.Dup",
		VarName:   "Dup",
		Package:   "agent.v1",
		ShortName: "Dup",
		Fields:    fields,
	}}, nil, nil, directory); err != nil {
		t.Fatal(err)
	}

	parser := protoparse.Parser{ImportPaths: []string{directory}}
	if _, err := parser.ParseFiles("agent_v1.proto"); err == nil {
		t.Fatal("protoparse accepted duplicate field numbers")
	}
}

// TestExtractMessagesAnonymousBaseClassAssignment 复现旧 daemon bundle 的匿名基类:
// `__protoMessage3179 = class extends CompactMessage {...}`,派生类继承它,
// 包前缀只在基类的 static $p() 里声明。
func TestExtractMessagesAnonymousBaseClassAssignment(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
__protoPackage187 = "agent.v1.";
__protoMessage3179 = class extends CompactMessage {
  static get runtime() { return defineOwn(this, "runtime", proto3); }
  static $p() { return __protoPackage187; }
};
AgentWebSocketHello = class _AgentWebSocketHello extends __protoMessage3179 {
  constructor(data) { super(); this.protocolVersion = AgentWebSocketProtocolVersion.UNSPECIFIED; proto3.util.initPartial(data, this); }
  static $() { return ["AgentWebSocketHello|1 protocol_version #0", AgentWebSocketProtocolVersion]; }
};
AgentWebSocketProtocolVersion = /* @__PURE__ */ enumType2(proto3, __protoPackage187, "AgentWebSocketProtocolVersion", [[0, "UNSPECIFIED"], [1, "V1"]], 1);
}`

	preserveExtractorState(t)
	activeModuleStarts = buildModuleStarts(bundle)

	messages := extractMessages(bundle, activeModuleStarts)
	if len(messages) != 1 {
		t.Fatalf("extracted %d messages, want 1: %#v", len(messages), messages)
	}
	if messages[0].TypeName != "agent.v1.AgentWebSocketHello" {
		t.Fatalf("typeName = %q, want agent.v1.AgentWebSocketHello", messages[0].TypeName)
	}
	if len(messages[0].Fields) != 1 || messages[0].Fields[0].Name != "protocol_version" {
		t.Fatalf("unexpected fields: %#v", messages[0].Fields)
	}

	enums := extractEnums(bundle, activeModuleStarts)
	if len(enums) != 1 || enums[0].TypeName != "agent.v1.AgentWebSocketProtocolVersion" {
		t.Fatalf("unexpected enums: %#v", enums)
	}
	if len(enums[0].Values) != 2 || enums[0].Values[1].Name != "V1" {
		t.Fatalf("unexpected enum values: %#v", enums[0].Values)
	}
}

// TestExtractEnumsPureAnnotatedEnumTypeFactory 验证 enumType2 工厂允许
// 带空格的 /* @__PURE__ */ 注释;daemon bundle 用该形式声明 410 个枚举。
func TestExtractEnumsPureAnnotatedEnumTypeFactory(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
const c = "agent.v1.";
const Role = /* @__PURE__ */ enumType2(proto3, c, "AgentMode", [[0, "UNSPECIFIED"], [1, "AGENT"]], 1);
}`

	enums := extractEnums(bundle, buildModuleStarts(bundle))
	if len(enums) != 1 {
		t.Fatalf("extracted %d enums, want 1: %#v", len(enums), enums)
	}
	if enums[0].TypeName != "agent.v1.AgentMode" || enums[0].VarName != "Role" {
		t.Fatalf("unexpected enum: %#v", enums[0])
	}
	if len(enums[0].Values) != 2 || enums[0].Values[1].No != 1 {
		t.Fatalf("unexpected enum values: %#v", enums[0].Values)
	}
}

// preserveExtractorState 记录提取器的包级可变状态,并在测试结束时恢复。
// 恢复捕获值而不是硬编码默认值,避免后续新增 strict=false 的用例污染其它测试。
func preserveExtractorState(t *testing.T) {
	t.Helper()
	moduleStarts := activeModuleStarts
	diagnostics := activeDiagnostics
	declarations := activeCoverageDeclarations
	strict := strictExtractionValidation
	t.Cleanup(func() {
		activeModuleStarts = moduleStarts
		activeDiagnostics = diagnostics
		activeCoverageDeclarations = declarations
		strictExtractionValidation = strict
	})
}

// captureFileOutput 临时把指定文件变量重定向到管道,返回 fn 写入的全部输出。
func captureFileOutput(t *testing.T, file **os.File, fn func()) string {
	t.Helper()
	original := *file
	r, w, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	*file = w
	defer func() { *file = original }()

	fn()
	if err := w.Close(); err != nil {
		t.Fatal(err)
	}
	data, err := io.ReadAll(r)
	if err != nil {
		t.Fatal(err)
	}
	if err := r.Close(); err != nil {
		t.Fatal(err)
	}
	return string(data)
}

// TestExtractMessagesSchemaClassWithMessageMap 端到端覆盖 schema 类声明与 9,#N map 字段。
func TestExtractMessagesSchemaClassWithMessageMap(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
class ye extends Object{static $p(){return"agent.v1."}}
class xr extends ye{static $(){return["ConversationState|1 root 9*|10 file_states 9,#0|12 plans 9,#1",Cr,ur]}}
class Cr extends ye{static $(){return["FileState|1 path 9"]}}
class ur extends ye{static $(){return["PlanRegistryEntry|1 name 9"]}}
}`

	preserveExtractorState(t)
	activeModuleStarts = buildModuleStarts(bundle)

	messages := extractMessages(bundle, activeModuleStarts)
	if len(messages) != 3 {
		t.Fatalf("extracted %d messages, want 3: %#v", len(messages), messages)
	}

	var state Message
	for _, message := range messages {
		if message.TypeName == "agent.v1.ConversationState" {
			state = message
		}
	}
	if state.TypeName == "" {
		t.Fatal("ConversationState not extracted")
	}
	if len(state.Fields) != 3 {
		t.Fatalf("ConversationState has %d fields, want 3: %#v", len(state.Fields), state.Fields)
	}

	var fileStates, plans *Field
	for i := range state.Fields {
		switch state.Fields[i].Name {
		case "file_states":
			fileStates = &state.Fields[i]
		case "plans":
			plans = &state.Fields[i]
		}
	}
	if fileStates == nil || fileStates.Kind != "map" || fileStates.MapValueKind != "message" || fileStates.MapValueT != "Cr" {
		t.Fatalf("file_states not extracted as message map: %#v", fileStates)
	}
	if plans == nil || plans.Kind != "map" || plans.MapValueKind != "message" || plans.MapValueT != "ur" {
		t.Fatalf("plans not extracted as message map: %#v", plans)
	}
}

// TestGoogleTypeKeepsQualifiedNameNextToSameNamedLocalType 验证 Google 标准类型
// 不会被同包同名类型遮蔽。
func TestGoogleTypeKeepsQualifiedNameNextToSameNamedLocalType(t *testing.T) {
	localEmpty := Message{
		TypeName:  "agent.v1.Empty",
		VarName:   "S5t",
		Package:   "agent.v1",
		ShortName: "Empty",
	}
	request := Message{
		TypeName:  "agent.v1.GetWorkerIdRequest",
		VarName:   "txf",
		Package:   "agent.v1",
		ShortName: "GetWorkerIdRequest",
		Fields: []Field{{
			No:   1,
			Name: "empty",
			Kind: "message",
			T:    "google.protobuf.Empty",
		}},
	}

	messages := []Message{localEmpty, request}
	resolver := newTypeResolver(messages, nil, nil, nil)

	previousCopiedTypes := copiedTypes
	t.Cleanup(func() { copiedTypes = previousCopiedTypes })
	copiedTypes = map[string]map[string]string{
		"agent.v1": {
			"Empty":              "local:agent.v1.Empty",
			"GetWorkerIdRequest": "local:agent.v1.GetWorkerIdRequest",
		},
	}

	directory := t.TempDir()
	if err := generateProtoFile("agent.v1", messages, nil, resolver, directory); err != nil {
		t.Fatal(err)
	}

	data, err := os.ReadFile(filepath.Join(directory, "agent_v1.proto"))
	if err != nil {
		t.Fatal(err)
	}
	body := string(data)

	if !strings.Contains(body, `import "google/protobuf/empty.proto";`) {
		t.Fatalf("missing empty.proto import:\n%s", body)
	}
	if !strings.Contains(body, "google.protobuf.Empty empty = 1;") {
		t.Fatalf("google.protobuf.Empty was shadowed:\n%s", body)
	}
}

// TestAliasResolutionPrefersCurrentModule 验证非点号 JS 别名优先绑定当前模块。
// 两个模块分别用同名 const X=... 指向不同消息；字段引用必须取本模块的 X,
// 不能因为另一模块的声明在字节距离上更近而串到别的类型。
func TestAliasResolutionPrefersCurrentModule(t *testing.T) {
	const prefix = `1:(e,t,n)=>{
Q.typeName="p.v1.MessageA",Q.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"a",kind:"scalar",T:9}]);
const X=Q;
},
2:(e,t,n)=>{
U.typeName="p.v1.Use",U.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"ref",kind:"message",T:X}]);
`
	// 把 MessageB 放到足够远，使“按字节距离最近”会错误选中上一模块的 MessageA。
	const suffix = `
R.typeName="p.v1.MessageB",R.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"b",kind:"scalar",T:9}]);
const X=R;
}`
	bundle := prefix + "// " + strings.Repeat("x", 2000) + suffix

	moduleStarts := buildModuleStarts(bundle)
	messages := extractMessages(bundle, moduleStarts)
	resolver := newTypeResolver(messages, nil, buildAliasIndex(bundle, moduleStarts), buildWebpackExportAliasIndex(bundle, moduleStarts))
	resolver.moduleImports = buildModuleImportIndex(bundle, moduleStarts)
	if got := len(resolver.byAlias["X"]); got != 2 {
		t.Fatalf("alias X has %d definitions, want 2", got)
	}

	var use Message
	for _, message := range messages {
		if message.TypeName == "p.v1.Use" {
			use = message
		}
	}
	if use.TypeName == "" || len(use.Fields) != 1 {
		t.Fatalf("Use message not extracted: %#v", use)
	}
	resolved, ok := resolver.ResolveTypeName(use.Fields[0].T.(string), use.Pos, use.ModuleStart, use.Package, "message")
	if !ok {
		t.Fatal("alias X did not resolve")
	}
	if resolved != "p.v1.MessageB" {
		t.Fatalf("alias X resolved to %q, want module-local p.v1.MessageB", resolved)
	}
}

// TestGenerateProtoFileReportsWriteFailure 验证输出目录不可写时返回错误,
// 而不是静默丢弃生成结果。
func TestGenerateProtoFileReportsWriteFailure(t *testing.T) {
	blocker := filepath.Join(t.TempDir(), "blocked")
	if err := os.WriteFile(blocker, []byte("not a directory"), 0644); err != nil {
		t.Fatal(err)
	}
	if err := generateProtoFile("example.v1", nil, nil, nil, blocker); err == nil {
		t.Fatal("generateProtoFile ignored an unwritable output path")
	}
}

// TestGenerateProtosReportsMkdirFailure 验证无法创建输出目录时返回错误。
func TestGenerateProtosReportsMkdirFailure(t *testing.T) {
	blocker := filepath.Join(t.TempDir(), "blocked")
	if err := os.WriteFile(blocker, []byte("not a directory"), 0644); err != nil {
		t.Fatal(err)
	}
	if err := generateProtos(nil, nil, nil, blocker); err == nil {
		t.Fatal("generateProtos ignored a failed MkdirAll")
	}
}

// TestExtractProtosFromFilesReportsUnreadableInput 验证读取失败以错误返回,
// 不再在库函数里直接退出进程。
func TestExtractProtosFromFilesReportsUnreadableInput(t *testing.T) {
	preserveExtractorState(t)
	SetStrictMode(true)
	err := ExtractProtosFromFiles(
		[]string{filepath.Join(t.TempDir(), "missing.js")},
		filepath.Join(t.TempDir(), "out"),
	)
	if err == nil {
		t.Fatal("ExtractProtosFromFiles accepted a missing input")
	}
	if !strings.Contains(err.Error(), "missing.js") {
		t.Fatalf("error does not name the missing input: %v", err)
	}
}

// TestRunCleansTempCopiesOnExtractionFailure 验证提取失败时 run 仍删除临时 bundle 副本。
// 失败由一条缺 name 的字段触发 strict 校验,这样临时目录一定已经创建过文件。
func TestRunCleansTempCopiesOnExtractionFailure(t *testing.T) {
	preserveExtractorState(t)
	SetStrictMode(true)

	work := t.TempDir()
	tmpRoot := t.TempDir()
	t.Setenv("TMPDIR", tmpRoot)

	bundlePath := filepath.Join(work, "bundle.js")
	const bundle = `1:(e,t,n)=>{
Q.typeName="p.v1.Bad",Q.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"ok",kind:"scalar",T:9},{no:2,kind:"scalar"}]);
}`
	if err := os.WriteFile(bundlePath, []byte(bundle), 0644); err != nil {
		t.Fatal(err)
	}

	var err error
	stdout := captureFileOutput(t, &os.Stdout, func() {
		err = run([]string{
			"-input", bundlePath,
			"-output", filepath.Join(work, "out"),
			"-skip-format",
		})
	})
	if err == nil {
		t.Fatal("run accepted a bundle that failed strict extraction")
	}

	// 先证明临时副本确实创建过,否则“临时目录为空”对“从未复制”同样成立。
	if !strings.Contains(stdout, "Copying 1 source bundle(s)") || !strings.Contains(stdout, "Source: "+bundlePath) {
		t.Fatalf("run never reported creating a temp copy:\n%s", stdout)
	}
	original, readOriginalErr := os.ReadFile(bundlePath)
	if readOriginalErr != nil {
		t.Fatal(readOriginalErr)
	}
	if string(original) != bundle {
		t.Fatalf("run modified the original input bundle:\n%s", original)
	}

	entries, readErr := os.ReadDir(tmpRoot)
	if readErr != nil {
		t.Fatal(readErr)
	}
	if len(entries) != 0 {
		names := make([]string, 0, len(entries))
		for _, entry := range entries {
			names = append(names, entry.Name())
		}
		t.Fatalf("temp bundle copies were not cleaned up: %v", names)
	}
}

// writeCoverageBundle 写入一个隔离的合成 bundle。
func writeCoverageBundle(t *testing.T, directory, name, body string) string {
	t.Helper()
	path := filepath.Join(directory, name)
	if err := os.WriteFile(path, []byte(body), 0644); err != nil {
		t.Fatal(err)
	}
	return path
}

// runCoverageExtraction 用 strict 模式提取给定 bundle,返回输出目录、错误与捕获的 stdout。
func runCoverageExtraction(t *testing.T, bundles ...string) (string, error, string) {
	t.Helper()
	preserveExtractorState(t)
	SetStrictMode(true)
	output := t.TempDir()
	var err error
	stdout := captureFileOutput(t, &os.Stdout, func() {
		err = ExtractProtosFromFiles(bundles, output)
	})
	return output, err, stdout
}

// assertCoverageRejected 断言 strict 提取因覆盖校验失败,且诊断包含全部期望 token。
// bundles 顺序参与断言:同一 fixture 的两种输入顺序都必须被拒绝。
func assertCoverageRejected(t *testing.T, wants []string, bundles ...string) {
	t.Helper()
	_, err, stdout := runCoverageExtraction(t, bundles...)
	if err == nil {
		t.Fatalf("extraction accepted rejected bundles %v:\n%s", bundles, stdout)
	}
	for _, want := range wants {
		if !strings.Contains(stdout, want) {
			t.Fatalf("diagnostics missing %q for bundles %v:\n%s", want, bundles, stdout)
		}
	}
}

// readGeneratedProto 读取生成文件;读取失败立即报告真实原因。
func readGeneratedProto(t *testing.T, output, file string) string {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(output, file))
	if err != nil {
		t.Fatalf("read generated %s: %v", file, err)
	}
	return string(data)
}

// TestSchemaDollarPrefixVariableIsExtracted 覆盖 $i 前缀变量、唯一 schema 消息与唯一 QT 枚举。
func TestSchemaDollarPrefixVariableIsExtracted(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
const $i="agent.v1.";
class base extends X{static $p(){return $i}}
class b extends base{static $(){return ["DollarPrefixMsg|1 id 9"]}}
var E=(0,o.QT)(proto3,$i,"DollarPrefixEnum",[[0,"UNSPECIFIED"]],1);
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "dollar-prefix.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("extraction failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	if !strings.Contains(proto, "message DollarPrefixMsg") {
		t.Fatalf("DollarPrefixMsg not extracted:\n%s", proto)
	}
	if !strings.Contains(proto, "enum DollarPrefixEnum") {
		t.Fatalf("DollarPrefixEnum not extracted:\n%s", proto)
	}
	for _, want := range []string{"schema=1/1", "qt=1/1", "coverage_unresolved=0", "conflicts=0"} {
		if !strings.Contains(stdout, want) {
			t.Fatalf("diagnostics missing %q:\n%s", want, stdout)
		}
	}
}

// TestSchemaDollarBaseAssignmentIsExtracted 覆盖 $base = class extends 形式的基类赋值。
func TestSchemaDollarBaseAssignmentIsExtracted(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
const p="agent.v1.";
$base = class extends X{static $p(){return p}};
class M extends $base{static $(){return ["DollarBaseMsg|1 id 9"]}}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "dollar-base.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("extraction failed: %v\n%s", err, stdout)
	}
	if proto := readGeneratedProto(t, output, "agent_v1.proto"); !strings.Contains(proto, "message DollarBaseMsg") {
		t.Fatalf("DollarBaseMsg not extracted:\n%s", proto)
	}
}

// TestCoverageFailsOnUniqueUnresolvedSchema 验证唯一 schema 消息缺少包前缀时 strict 失败。
func TestCoverageFailsOnUniqueUnresolvedSchema(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
Q.typeName="agent.v1.GoodOne",Q.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"id",kind:"scalar",T:9}]);
class orphan extends MissingBase{static $(){return ["UniqueOrphan|1 id 9"]}}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "orphan.js", bundle)
	_, err, stdout := runCoverageExtraction(t, path)
	if err == nil {
		t.Fatalf("strict extraction accepted a unique unresolved schema message:\n%s", stdout)
	}
	for _, want := range []string{"schema:UniqueOrphan", "coverage_unresolved=1"} {
		if !strings.Contains(stdout, want) {
			t.Fatalf("diagnostics missing %q:\n%s", want, stdout)
		}
	}
}

// TestCoverageFailsOnUniqueUnresolvedQT 验证唯一 QT/enumType2 枚举缺少包前缀时 strict 失败。
func TestCoverageFailsOnUniqueUnresolvedQT(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
Q.typeName="agent.v1.GoodOne",Q.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"id",kind:"scalar",T:9}]);
var E=(0,o.QT)(proto3,undefinedPrefix,"UniqueQtEnum",[[0,"UNSPECIFIED"]],1);
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "qt-orphan.js", bundle)
	_, err, stdout := runCoverageExtraction(t, path)
	if err == nil {
		t.Fatalf("strict extraction accepted a unique unresolved QT enum:\n%s", stdout)
	}
	for _, want := range []string{"qt:UniqueQtEnum", "coverage_unresolved=1"} {
		if !strings.Contains(stdout, want) {
			t.Fatalf("diagnostics missing %q:\n%s", want, stdout)
		}
	}
}

// TestCoverageRejectsUnresolvedDuplicate 验证包前缀未解析的声明不能凭短名/字段
// 相同就当作已提取类型的重复;必须 fail-closed。
func TestCoverageRejectsUnresolvedDuplicate(t *testing.T) {
	const resolved = `1:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
class a extends base{static $(){return ["DupMsg|1 id 9"]}}
}`
	const unresolved = `1:(e,t,n)=>{
class orphan extends MissingBase{static $(){return ["DupMsg|1 id 9"]}}
}`
	directory := t.TempDir()
	first := writeCoverageBundle(t, directory, "dup-a.js", resolved)
	second := writeCoverageBundle(t, directory, "dup-b.js", unresolved)
	assertCoverageRejected(t, []string{"coverage_unresolved=1", "schema:DupMsg"}, first, second)
}

// TestCoverageRejectsConflictingResolvedDuplicate 验证两个已解析重复声明字段不同时 strict 失败。
func TestCoverageRejectsConflictingResolvedDuplicate(t *testing.T) {
	const first = `1:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
class a extends base{static $(){return ["DupMsg|1 id 9"]}}
}`
	const second = `1:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
class b extends base{static $(){return ["DupMsg|1 name 9"]}}
}`
	directory := t.TempDir()
	firstPath := writeCoverageBundle(t, directory, "dup-a.js", first)
	secondPath := writeCoverageBundle(t, directory, "dup-b.js", second)
	assertCoverageRejected(t, []string{"conflicts=1", "DupMsg", "duplicate declarations differ"}, firstPath, secondPath)
}

// TestCoverageRejectsConflictingUnresolvedDuplicate 验证未解析重复声明字段不同时 strict 失败。
func TestCoverageRejectsConflictingUnresolvedDuplicate(t *testing.T) {
	const resolved = `1:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
class a extends base{static $(){return ["DupMsg|1 id 9"]}}
}`
	const unresolved = `1:(e,t,n)=>{
class orphan extends MissingBase{static $(){return ["DupMsg|1 name 9"]}}
}`
	directory := t.TempDir()
	first := writeCoverageBundle(t, directory, "dup-a.js", resolved)
	second := writeCoverageBundle(t, directory, "dup-b.js", unresolved)
	assertCoverageRejected(t, []string{"coverage_unresolved=1", "schema:DupMsg"}, first, second)
}

// TestCoverageNormalizesSchemaAliases 验证 schema 的 #N 局部别名先解析再比较,
// 不会把合法的重复声明误判为字段冲突。
func TestCoverageNormalizesSchemaAliases(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
class ye extends H{static $p(){return "agent.v1."}}
class Cr extends ye{static $(){return ["FileState|1 path 9"]}}
class St extends ye{static $(){return ["State|1 file #0",Cr]}}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "alias.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("schema alias extraction failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	for _, want := range []string{"message FileState", "message State", "FileState file = 1"} {
		if !strings.Contains(proto, want) {
			t.Fatalf("generated proto missing %q:\n%s", want, proto)
		}
	}
	if !strings.Contains(stdout, "conflicts=0") {
		t.Fatalf("schema alias reported a false conflict:\n%s", stdout)
	}
}

// TestCoverageNormalizesEnumValuePrefixes 验证 QT 短值名与 makeEnum 全值名按同一规则比较。
func TestCoverageNormalizesEnumValuePrefixes(t *testing.T) {
	const qt = `1:(e,t,n)=>{
var E=(0,o.QT)(proto3,"agent.v1.","AgentMode",[[0,"UNSPECIFIED"],[1,"AGENT"]],1);
}`
	const factory = `1:(e,t,n)=>{
var E=M.makeEnum("agent.v1.AgentMode",[{no:0,name:"AGENT_MODE_UNSPECIFIED",localName:"UNSPECIFIED"},{no:1,name:"AGENT_MODE_AGENT",localName:"AGENT"}]);
}`
	directory := t.TempDir()
	first := writeCoverageBundle(t, directory, "qt.js", qt)
	second := writeCoverageBundle(t, directory, "factory.js", factory)
	_, err, stdout := runCoverageExtraction(t, first, second)
	if err != nil {
		t.Fatalf("equivalent enum value names reported a conflict: %v\n%s", err, stdout)
	}
	if !strings.Contains(stdout, "conflicts=0") {
		t.Fatalf("equivalent enum value names reported a conflict:\n%s", stdout)
	}
}

// TestCoverageRejectsConflictingEnumValues 验证规范化后仍不同的枚举值触发 strict 失败。
func TestCoverageRejectsConflictingEnumValues(t *testing.T) {
	const qt = `1:(e,t,n)=>{
var E=(0,o.QT)(proto3,"agent.v1.","AgentMode",[[0,"UNSPECIFIED"]],1);
}`
	const factory = `1:(e,t,n)=>{
var E=M.makeEnum("agent.v1.AgentMode",[{no:0,name:"AGENT_MODE_UNKNOWN",localName:"UNKNOWN"},{no:1,name:"AGENT_MODE_AGENT",localName:"AGENT"}]);
}`
	directory := t.TempDir()
	first := writeCoverageBundle(t, directory, "factory.js", factory)
	second := writeCoverageBundle(t, directory, "qt.js", qt)
	assertCoverageRejected(t, []string{"conflicts=1", "AgentMode", "duplicate declarations differ"}, first, second)
}

// TestCoverageRejectsFieldSubset 验证字段数不同的重复声明在 strict 下是冲突,
// 不把“后一个声明是前一个子集”当作较旧版本放行;两种输入顺序都必须失败。
func TestCoverageRejectsFieldSubset(t *testing.T) {
	const twoFields = `1:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
class a extends base{static $(){return ["OldMsg|1 id 9|2 name 9"]}}
}`
	const oneField = `1:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
class b extends base{static $(){return ["OldMsg|1 id 9"]}}
}`
	directory := t.TempDir()
	twoFieldsPath := writeCoverageBundle(t, directory, "two.js", twoFields)
	oneFieldPath := writeCoverageBundle(t, directory, "one.js", oneField)
	wants := []string{"conflicts=1", "OldMsg", "schema=2/2"}
	for _, order := range [][]string{{twoFieldsPath, oneFieldPath}, {oneFieldPath, twoFieldsPath}} {
		assertCoverageRejected(t, wants, order...)
	}
}

// TestCoverageRejectsEnumSubset 验证枚举值子集同样按冲突处理,且与输入顺序无关。
func TestCoverageRejectsEnumSubset(t *testing.T) {
	const twoValues = `1:(e,t,n)=>{
var E=M.makeEnum("agent.v1.AgentMode",[{no:0,name:"AGENT_MODE_UNSPECIFIED",localName:"UNSPECIFIED"},{no:1,name:"AGENT_MODE_AGENT",localName:"AGENT"}]);
}`
	const oneValue = `1:(e,t,n)=>{
var E=(0,o.QT)(proto3,"agent.v1.","AgentMode",[[0,"UNSPECIFIED"]],1);
}`
	directory := t.TempDir()
	twoValuesPath := writeCoverageBundle(t, directory, "two.js", twoValues)
	oneValuePath := writeCoverageBundle(t, directory, "one.js", oneValue)
	wants := []string{"conflicts=1", "AgentMode"}
	for _, order := range [][]string{{twoValuesPath, oneValuePath}, {oneValuePath, twoValuesPath}} {
		assertCoverageRejected(t, wants, order...)
	}
}

// TestSchemaRefResolvesEnumKind 验证 schema #N 引用按未知类别解析后回填 enum Kind,
// 而不是把同名的 message 当作字段类型。
func TestSchemaRefResolvesEnumKind(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
const p="agent.v1.";
class base extends X{static $p(){return p}}
var E=(0,o.QT)(proto3,p,"Color",[[0,"UNSPECIFIED"]],1);
class M extends base{static $(){return ["Holder|1 color #0",E]}}
class Q extends base{static $(){return ["ColorMessage|1 value 9"]}}
Q.typeName="agent.v1.ColorMessage",Q.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"value",kind:"scalar",T:9}]);
}`
	moduleStarts := buildModuleStarts(bundle)
	preserveExtractorState(t)
	activeModuleStarts = moduleStarts
	activeDiagnostics = newExtractionDiagnostics()

	messages := extractMessages(bundle, moduleStarts)
	enums := extractEnums(bundle, moduleStarts)
	resolver := newTypeResolver(messages, enums, buildAliasIndex(bundle, moduleStarts), buildWebpackExportAliasIndex(bundle, moduleStarts))
	resolver.moduleImports = buildModuleImportIndex(bundle, moduleStarts)
	normalizeTypeReferences(messages, resolver)

	var holder Message
	for _, message := range messages {
		if message.TypeName == "agent.v1.Holder" {
			holder = message
		}
	}
	if holder.TypeName == "" || len(holder.Fields) != 1 {
		t.Fatalf("Holder not extracted: %#v", holder)
	}
	if holder.Fields[0].Kind != "enum" || holder.Fields[0].T != "agent.v1.Color" {
		t.Fatalf("schema #N bound to %#v, want enum agent.v1.Color", holder.Fields[0])
	}
}

// TestCoverageRejectsScalarTypeMismatch 验证标量 T 必须一致。
func TestCoverageRejectsScalarTypeMismatch(t *testing.T) {
	const stringField = `1:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
class a extends base{static $(){return ["ScalarMsg|1 id 9"]}}
}`
	const boolField = `1:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
class b extends base{static $(){return ["ScalarMsg|1 id 8"]}}
}`
	directory := t.TempDir()
	first := writeCoverageBundle(t, directory, "string.js", stringField)
	second := writeCoverageBundle(t, directory, "bool.js", boolField)
	assertCoverageRejected(t, []string{"conflicts=1", "ScalarMsg", "duplicate declarations differ"}, first, second)
}

// TestCoverageRejectsCrossPackageShortName 验证未解析声明不能凭跨包短名当作重复。
func TestCoverageRejectsCrossPackageShortName(t *testing.T) {
	const resolved = `1:(e,t,n)=>{
Q.typeName="agent.v1.Foo",Q.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"id",kind:"scalar",T:9}]);
}`
	const unresolved = `1:(e,t,n)=>{
class orphan extends MissingBase{static $(){return ["Foo|1 id 9"]}}
}`
	directory := t.TempDir()
	first := writeCoverageBundle(t, directory, "resolved.js", resolved)
	second := writeCoverageBundle(t, directory, "unresolved.js", unresolved)
	assertCoverageRejected(t, []string{"coverage_unresolved=1", "schema:Foo"}, first, second)
}

// TestCoverageRejectsSchemaRefKindMismatch 验证两个已解析 schema #N 引用
// 指向不同类型（enum vs message）时是冲突，不是 unknown。
func TestCoverageRejectsSchemaRefKindMismatch(t *testing.T) {
	const enumHolder = `1:(e,t,n)=>{
var Color=(0,o.QT)(proto3,"agent.v1.","Color",[[0,"UNSPECIFIED"]],1);
class base extends X{static $p(){return "agent.v1."}}
class a extends base{static $(){return ["Holder|1 color #0",Color]}}
}`
	const messageHolder = `1:(e,t,n)=>{
Red.typeName="agent.v1.Red",Red.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"value",kind:"scalar",T:9}]);
class base extends X{static $p(){return "agent.v1."}}
class b extends base{static $(){return ["Holder|1 color #0",Red]}}
}`
	directory := t.TempDir()
	first := writeCoverageBundle(t, directory, "enum.js", enumHolder)
	second := writeCoverageBundle(t, directory, "message.js", messageHolder)
	assertCoverageRejected(t, []string{"conflicts=1", "Holder", "duplicate declarations differ"}, first, second)
}

// TestCoverageRejectsFullyQualifiedTypeMismatch 验证两个已解析全限定类型不同时是冲突。
func TestCoverageRejectsFullyQualifiedTypeMismatch(t *testing.T) {
	const refA = `1:(e,t,n)=>{
A.typeName="agent.v1.A",A.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"value",kind:"scalar",T:9}]);
B.typeName="agent.v1.B",B.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"value",kind:"scalar",T:9}]);
class base extends X{static $p(){return "agent.v1."}}
class h extends base{static $(){return ["FullHolder|1 ref #0",A]}}
}`
	const refB = `1:(e,t,n)=>{
A.typeName="agent.v1.A",A.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"value",kind:"scalar",T:9}]);
B.typeName="agent.v1.B",B.fields=n.proto3.util.newFieldList(()=>[{no:1,name:"value",kind:"scalar",T:9}]);
class base extends X{static $p(){return "agent.v1."}}
class h extends base{static $(){return ["FullHolder|1 ref #0",B]}}
}`
	directory := t.TempDir()
	first := writeCoverageBundle(t, directory, "a.js", refA)
	second := writeCoverageBundle(t, directory, "b.js", refB)
	assertCoverageRejected(t, []string{"conflicts=1", "FullHolder"}, first, second)
}

// TestLegacyDuplicateConflictRejected 验证 legacy makeMessageType 重复不一致时失败，
// 且两种输入顺序都失败。
func TestLegacyDuplicateConflictRejected(t *testing.T) {
	const fieldA = `1:(e,t,n)=>{
Legacy=n.makeMessageType("p.v1.Legacy",()=>[{no:1,name:"a",kind:"scalar",T:9}]);
}`
	const fieldB = `1:(e,t,n)=>{
Legacy=n.makeMessageType("p.v1.Legacy",()=>[{no:1,name:"b",kind:"scalar",T:9}]);
}`
	directory := t.TempDir()
	a := writeCoverageBundle(t, directory, "a.js", fieldA)
	b := writeCoverageBundle(t, directory, "b.js", fieldB)
	wants := []string{"conflicts=1", "Legacy", "duplicate declarations differ"}
	for _, order := range [][]string{{a, b}, {b, a}} {
		assertCoverageRejected(t, wants, order...)
	}
}

// TestGlobalModuleExportResolvesCrossBundleRef 验证跨 bundle 的模块导出引用
// 能按模块编号/导出名解析为全限定类型，而不是停留在 $.T 别名。
func TestGlobalModuleExportResolvesCrossBundleRef(t *testing.T) {
	const provider = `1:(e,t,n)=>{
n.d(t,{T:()=>T});
class base extends X{static $p(){return "agent.v1."}}
class T extends base{static $(){return ["Target|1 id 9"]}}
}`
	const consumer = `2:(e,t,n)=>{
var $=n(1);
class base extends X{static $p(){return "agent.v1."}}
class h extends base{static $(){return ["Holder|1 target #0",$.T]}}
}`
	directory := t.TempDir()
	first := writeCoverageBundle(t, directory, "provider.js", provider)
	second := writeCoverageBundle(t, directory, "consumer.js", consumer)
	output, err, stdout := runCoverageExtraction(t, first, second)
	if err != nil {
		t.Fatalf("cross-bundle module export not resolved: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	if !strings.Contains(proto, "Target target = 1;") {
		t.Fatalf("cross-bundle ref was not resolved to Target:\n%s", proto)
	}
	for _, want := range []string{"conflicts=0", "coverage_unresolved=0"} {
		if !strings.Contains(stdout, want) {
			t.Fatalf("diagnostics missing %q:\n%s", want, stdout)
		}
	}
}

// TestSchemaAssignedClassVarIsResolvable 验证 `Outer = class _Inner extends Base`
// 形式同时登记外层变量名;后续字段引用 Outer 时必须解析到同一 schema 类型。
func TestSchemaAssignedClassVarIsResolvable(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
File2 = class _File extends base{static $(){return ["File|1 id 9"]}}
$Anon = class extends base{static $(){return ["AnonFile|1 id 9"]}}
class h extends base{static $(){return ["Holder|1 file #0|2 anon #1",File2,$Anon]}}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "assigned-class.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("assigned schema class failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	for _, want := range []string{"message File", "File file = 1;", "message AnonFile", "AnonFile anon = 2;"} {
		if !strings.Contains(proto, want) {
			t.Fatalf("assigned class var not resolved (%q):\n%s", want, proto)
		}
	}
}

// TestWrappedQTEnumIsExtracted 验证 `(n.proto3,(0,o.QT)(...))` 包装形式
// 与直接 QT 调用同样登记枚举,字段引用 #N 不落到同名消息。
func TestWrappedQTEnumIsExtracted(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
var E=(n.proto3,(0,o.QT)(proto3,"agent.v1.","WrappedEnum",[[0,"UNSPECIFIED"],[1,"A"]],1));
class h extends base{static $(){return ["WrappedHolder|1 kind #0",E]}}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "wrapped-qt.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("wrapped QT enum failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	for _, want := range []string{"enum WrappedEnum", "WrappedEnum kind = 1;"} {
		if !strings.Contains(proto, want) {
			t.Fatalf("wrapped QT enum not extracted (%q):\n%s", want, proto)
		}
	}
}

// TestSemicolonAssignedGoogleMessageIsResolved 验证 `X.typeName=...; X.fields=...`
// 分号形式仍登记为类型符号,引用 X 的字段解析为 google.protobuf.Timestamp。
func TestSemicolonAssignedGoogleMessageIsResolved(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
Ts.typeName = "google.protobuf.Timestamp";
Ts.fields = n.proto3.util.newFieldList(()=>[{no:1,name:"seconds",kind:"scalar",T:3}]);
class base extends X{static $p(){return "agent.v1."}}
class h extends base{static $(){return ["Holder|1 ts #0",Ts]}}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "semicolon-google.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("semicolon google message failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	if !strings.Contains(proto, "google.protobuf.Timestamp ts = 1;") {
		t.Fatalf("semicolon assignment not resolved:\n%s", proto)
	}
}

// TestSingleQuotedSchemaDeclarationIsExtracted 验证 schema 字符串使用单引号时同样提取,
// 不能再作为 declarationCoverage 的静默缺口。
func TestSingleQuotedSchemaDeclarationIsExtracted(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
class base extends X{static $p(){return 'agent.v1.'}}
class g extends base{static $(){return ["GoodOne|1 id 9"]}}
class b extends base{static $(){return ['ShapeMsg|1 id 9']}}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "single-quote.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("single-quoted schema failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	for _, want := range []string{"message GoodOne", "message ShapeMsg"} {
		if !strings.Contains(proto, want) {
			t.Fatalf("single-quoted schema missing %q:\n%s", want, proto)
		}
	}
	if !strings.Contains(stdout, "schema=2/2") {
		t.Fatalf("single-quoted schema not counted:\n%s", stdout)
	}
}

// TestUnparsedSchemaMarkerFailsStrict 验证带 static $() 但 schema 字符串无法解析的类
// 仍计入覆盖并 fail-closed,而不是从 declarationCoverage 消失。
func TestUnparsedSchemaMarkerFailsStrict(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
class b extends base{static $(){return schemaVariable}}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "unparsed-schema.js", bundle)
	_, err, stdout := runCoverageExtraction(t, path)
	if err == nil {
		t.Fatalf("unparsed schema declaration accepted:\n%s", stdout)
	}
	if !strings.Contains(stdout, "schema:b") {
		t.Fatalf("unparsed schema declaration is missing from diagnostics:\n%s", stdout)
	}
}

// TestAmbiguousCrossModuleSymbolFails 验证裸符号只在同一模块内绑定;
// 多个模块声明同名变量且类型不同时必须 fail-closed,不能按源码距离猜一个。
func TestAmbiguousCrossModuleSymbolFails(t *testing.T) {
	const first = `1:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
rr = class _A extends base{static $(){return ["TypeA|1 id 9"]}}
}`
	const second = `2:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
rr = class _B extends base{static $(){return ["TypeB|1 id 9"]}}
}`
	const consumer = `3:(e,t,n)=>{
class base extends X{static $p(){return "agent.v1."}}
class h extends base{static $(){return ["Holder|1 ref #0",rr]}}
}`
	directory := t.TempDir()
	a := writeCoverageBundle(t, directory, "a.js", first)
	b := writeCoverageBundle(t, directory, "b.js", second)
	c := writeCoverageBundle(t, directory, "c.js", consumer)
	_, err, stdout := runCoverageExtraction(t, a, b, c)
	if err == nil {
		t.Fatalf("ambiguous cross-module symbol accepted:\n%s", stdout)
	}
	if !strings.Contains(stdout, ", unresolved=1,") {
		t.Fatalf("ambiguous symbol not reported unresolved:\n%s", stdout)
	}
}

// TestGlobalUniqueShortNameResolvesImportedRef 验证 bundle 内未声明的导入表达式
// (`n.Value`) 可回退到全局唯一的协议类型;唯一性不足时必须失败。
func TestGlobalUniqueShortNameResolvesImportedRef(t *testing.T) {
	const provider = `1:(e,t,n)=>{
Value.typeName = "google.protobuf.Value";
Value.fields = n.proto3.util.newFieldList(()=>[{no:1,name:"null_value",kind:"scalar",T:8}]);
class base extends X{static $p(){return "agent.v1."}}
class a extends base{static $(){return ["Holder|1 schema #0",Value]}}
}`
	const consumer = `2:(e,t,n)=>{
var r=n(1);
class base extends X{static $p(){return "agent.v1."}}
class h extends base{static $(){return ["Holder|1 schema #0",r.Value]}}
}`
	directory := t.TempDir()
	first := writeCoverageBundle(t, directory, "provider.js", provider)
	second := writeCoverageBundle(t, directory, "consumer.js", consumer)
	output, err, stdout := runCoverageExtraction(t, first, second)
	if err != nil {
		t.Fatalf("globally unique short name not resolved: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	if !strings.Contains(proto, "google.protobuf.Value schema = 1;") {
		t.Fatalf("imported ref not resolved:\n%s", proto)
	}
}

// TestCommonJSExportResolvesModuleRef 验证 `exports2.Empty = Empty2` 这类
// CommonJS 导出能按模块编号解析 `n.Empty`,与全限定引用比较一致。
func TestCommonJSExportResolvesModuleRef(t *testing.T) {
	const provider = `1:(e,t,n)=>{
Empty2.typeName = "google.protobuf.Empty";
Empty2.fields = n.proto3.util.newFieldList(()=>[]);
exports2.Empty = Empty2;
}`
	const consumer = `2:(e,t,n)=>{
var r=n(1);
class base extends X{static $p(){return "agent.v1."}}
class local extends base{static $(){return ["Empty|1 id 9"]}}
class a extends base{static $(){return ["Holder|1 empty #0",r.Empty]}}
}`
	const reference = `3:(e,t,n)=>{
Empty2.typeName = "google.protobuf.Empty";
Empty2.fields = n.proto3.util.newFieldList(()=>[]);
H = n.makeMessageType("agent.v1.Holder",()=>[{no:1,name:"empty",kind:"message",T:Empty2}]);
}`
	directory := t.TempDir()
	first := writeCoverageBundle(t, directory, "provider.js", provider)
	second := writeCoverageBundle(t, directory, "consumer.js", consumer)
	third := writeCoverageBundle(t, directory, "reference.js", reference)
	output, err, stdout := runCoverageExtraction(t, first, second, third)
	if err != nil {
		t.Fatalf("commonjs export not resolved: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	if !strings.Contains(proto, "google.protobuf.Empty empty = 1;") {
		t.Fatalf("commonjs export ref not resolved:\n%s", proto)
	}
	for _, want := range []string{"conflicts=0", ", unresolved=0,"} {
		if !strings.Contains(stdout, want) {
			t.Fatalf("diagnostics missing %q:\n%s", want, stdout)
		}
	}
}

// TestDollarModuleAssignedGoogleMessage 验证 `$e.util.newFieldList` 这类
// 以 $ 开头的模块变量不会让 typeName/fields 赋值形式漏提取。
func TestDollarModuleAssignedGoogleMessage(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
const $e={util:{newFieldList:(f)=>f()}};
An.runtime=$e,An.typeName="google.protobuf.Timestamp",An.fields=$e.util.newFieldList(()=>[{no:1,name:"seconds",kind:"scalar",T:3}]);
class base extends X{static $p(){return "agent.v1."}}
class h extends base{static $(){return ["Holder|1 ts #0",An]}}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "dollar-fieldlist.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("dollar module fieldlist failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	if !strings.Contains(proto, "google.protobuf.Timestamp ts = 1;") {
		t.Fatalf("dollar module assignment not extracted:\n%s", proto)
	}
}

// TestJSExponentFieldNumber 验证 minifier 的 1e3 字段编号按 1000 输出。
func TestJSExponentFieldNumber(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
var msg=n.makeMessageType("agent.v1.ExponentMsg",()=>[{no:1e3,name:"value",kind:"scalar",T:9}]);
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "exponent-field.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("exponent field number failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	if !strings.Contains(proto, "string value = 1000;") {
		t.Fatalf("exponent field number not normalized:\n%s", proto)
	}
}

// TestMapEnumValueUsesGetEnumType 验证 map 值里的 S.getEnumType(E) 解析为枚举。
func TestMapEnumValueUsesGetEnumType(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
var E=S.makeEnum("agent.v1.ToolKind",[{no:0,name:"TOOL_KIND_UNSPECIFIED",localName:"UNSPECIFIED"}]);
var msg=n.makeMessageType("agent.v1.MapEnumMsg",()=>[{no:1,name:"tools",kind:"map",K:9,V:{kind:"enum",T:S.getEnumType(E)}}]);
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "map-enum.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("map enum value failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	if !strings.Contains(proto, "map<string, ToolKind> tools = 1;") {
		t.Fatalf("map enum value not resolved:\n%s", proto)
	}
}

// TestEsmAliasModuleScopesPackagePrefix 验证 `W({"file"(){...}})` 模块边界
// 阻止同名 __protoPackage 变量把 agent.v1 包泄漏到 aiserver.v1。
func TestEsmAliasModuleScopesPackagePrefix(t *testing.T) {
	const bundle = `var w=W({"agent.js"(){"use strict";__protoPackage="agent.v1.";__protoMessage=class extends CompactMessage{static $p(){return __protoPackage}};AgentMsg=class extends __protoMessage{static $(){return ["AgentMsg|1 id 9"]}}}}),x=W({"aiserver.js"(){"use strict";__protoPackage="aiserver.v1.";__protoMessage=class extends CompactMessage{static $p(){return __protoPackage}};AiserverMsg=class extends __protoMessage{static $(){return ["AiserverMsg|1 id 9"]}}}});`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "esm-alias.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("esm alias modules failed: %v\n%s", err, stdout)
	}
	agent := readGeneratedProto(t, output, "agent_v1.proto")
	aiserver := readGeneratedProto(t, output, "aiserver_v1.proto")
	if !strings.Contains(agent, "message AgentMsg") || strings.Contains(agent, "message AiserverMsg") {
		t.Fatalf("agent module leaked another package:\n%s", agent)
	}
	if !strings.Contains(aiserver, "message AiserverMsg") || strings.Contains(aiserver, "message AgentMsg") {
		t.Fatalf("aiserver module leaked another package:\n%s", aiserver)
	}
}

// TestLineContinuationJoinsIdentifiers 验证 esbuild 在字符串里折行后类型/包名仍然完整。
func TestLineContinuationJoinsIdentifiers(t *testing.T) {
	bundle := "1:(e,t,n)=>{\n" +
		"class base extends X{static $p(){return \"agent\\\n.v1.\"}}\n" +
		"class h extends base{static $(){return [\"Cont\\\ninued|1 n\\\name 9\"]}}\n" +
		"}"
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "continuation.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("line continuation failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	for _, want := range []string{"message Continued", "string name = 1;"} {
		if !strings.Contains(strings.ReplaceAll(proto, "\n", " "), want) {
			t.Fatalf("line continuation not joined (%q):\n%s", want, proto)
		}
	}
}

// TestEllipsisPackagePrefixIsRejected 验证 minifier 的 "..." 省略号不会被当成包名。
func TestEllipsisPackagePrefixIsRejected(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
const s="...";
class base extends X{static $p(){return s}}
class h extends base{static $(){return ["EllipsisMsg|1 id 9"]}}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "ellipsis.js", bundle)
	_, err, stdout := runCoverageExtraction(t, path)
	if err == nil {
		t.Fatalf("ellipsis package prefix was accepted:\n%s", stdout)
	}
}

// TestWebpackMethodShorthandModuleScopesPrefix 验证 3.27 的 `8055(t){...}`
// 方法简写模块仍被识别为作用域,包前缀变量不会跨模块串扰。
func TestWebpackMethodShorthandModuleScopesPrefix(t *testing.T) {
	const bundle = `(()=>{var t={8055(t){var s="agent.v1.";class base extends X{static $p(){return s}}class h extends base{static $(){return ["ShorthandAgent|1 id 9"]}}},8060(t){var s="aiserver.v1.";class base extends X{static $p(){return s}}class h extends base{static $(){return ["ShorthandAiserver|1 id 9"]}}}};})()`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "method-modules.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("method shorthand modules failed: %v\n%s", err, stdout)
	}
	agent := readGeneratedProto(t, output, "agent_v1.proto")
	aiserver := readGeneratedProto(t, output, "aiserver_v1.proto")
	if !strings.Contains(agent, "message ShorthandAgent") || strings.Contains(agent, "message ShorthandAiserver") {
		t.Fatalf("agent module leaked another package:\n%s", agent)
	}
	if !strings.Contains(aiserver, "message ShorthandAiserver") || strings.Contains(aiserver, "message ShorthandAgent") {
		t.Fatalf("aiserver module leaked another package:\n%s", aiserver)
	}
}

// TestForwardDeclaredPackagePrefixIsResolved 验证 3.27 压缩产物把 const 包前缀
// 放在 class 之后时仍能解析,而不是要求声明顺序。
func TestForwardDeclaredPackagePrefixIsResolved(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
class base extends X{static $p(){return later}}
class h extends base{static $(){return ["ForwardMsg|1 id 9"]}}
const later="agent.v1.";
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "forward-prefix.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("forward package prefix failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	if !strings.Contains(proto, "message ForwardMsg") {
		t.Fatalf("forward package prefix not resolved:\n%s", proto)
	}
}

// TestCommaExpressionPackagePrefixIsResolved 验证 `X=(a,b,"pkg.v1.")` 形式。
func TestCommaExpressionPackagePrefixIsResolved(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
const later=(n.Unary,n.Unary,"agent.v1.");
class base extends X{static $p(){return later}}
class h extends base{static $(){return ["CommaPrefixMsg|1 id 9"]}}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "comma-prefix.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("comma package prefix failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	if !strings.Contains(proto, "message CommaPrefixMsg") {
		t.Fatalf("comma package prefix not resolved:\n%s", proto)
	}
}

// TestWrappedArrowFactoryIsExtracted 验证 esbuild 的 `((()=>[...]))` 包装。
func TestWrappedArrowFactoryIsExtracted(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
var msg=n.makeMessageType("agent.v1.WrappedFactoryMsg",((()=>[{no:1,name:"id",kind:"scalar",T:9}])));
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "wrapped-factory.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("wrapped factory failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	if !strings.Contains(proto, "message WrappedFactoryMsg") {
		t.Fatalf("wrapped factory not extracted:\n%s", proto)
	}
}

// TestExternalTypeNameAssignmentAndAliasChain 验证 `const Bn=class ...;`
// 之后用 `Bn.typeName=...,Bn.fields=newFieldList((()=>[...]))` 注册的 Google
// 类型,以及 `let qn=Bn` 别名链。
func TestExternalTypeNameAssignmentAndAliasChain(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
const Bn=class e extends M{};
Bn.runtime=$e,Bn.typeName="google.protobuf.Value",Bn.fields=$e.util.newFieldList((()=>[{no:1,name:"null_value",kind:"enum",T:$e.getEnumType(NullValue)}]));
let qn=Bn;
var msg=n.makeMessageType("agent.v1.Holder",((()=>[{no:1,name:"value",kind:"message",T:qn,opt:!0}])));
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "external-typeName.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("external typeName failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	if !strings.Contains(proto, "google.protobuf.Value value = 1;") {
		t.Fatalf("external typeName alias not resolved:\n%s", proto)
	}
}

// TestStaticTypeNameAndFieldsClassIsExtracted 验证 3.27 glass bundle 的
// `static typeName`/`static fields` 类形态。
func TestStaticTypeNameAndFieldsClassIsExtracted(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
const A=e(9507);
class base extends X{static $p(){return "agent.v1."}}
class known extends base{static $(){return ["Known|1 id 9"]}}
StaticOnly=class hfr extends Wm{constructor(){super()}static runtime=A; static typeName="agent.v1.StaticOnly"; static fields=A.util.newFieldList(()=>[{no:1,name:"org",kind:"scalar",T:9},{no:2,name:"name",kind:"scalar",T:9}])}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "static-class.js", bundle)
	output, err, stdout := runCoverageExtraction(t, path)
	if err != nil {
		t.Fatalf("static class failed: %v\n%s", err, stdout)
	}
	proto := readGeneratedProto(t, output, "agent_v1.proto")
	for _, want := range []string{"message StaticOnly", "string org = 1;", "string name = 2;", "message Known"} {
		if !strings.Contains(proto, want) {
			t.Fatalf("static class missing %q:\n%s", want, proto)
		}
	}
}

// TestUnparsedStaticTypeNameFailsStrict 验证 static typeName 被计入覆盖,
// 即使 fields 形态无法解析也不能静默通过。
func TestUnparsedStaticTypeNameFailsStrict(t *testing.T) {
	const bundle = `1:(e,t,n)=>{
Broken=class hfr extends Wm{constructor(){super()}static runtime=A; static typeName="agent.v1.Broken"; static fields=unknownFactory()}
}`
	directory := t.TempDir()
	path := writeCoverageBundle(t, directory, "static-broken.js", bundle)
	_, err, stdout := runCoverageExtraction(t, path)
	if err == nil {
		t.Fatalf("unparsed static class was accepted:\n%s", stdout)
	}
	if !strings.Contains(stdout, "agent.v1.Broken") {
		t.Fatalf("diagnostics do not name the missing static type:\n%s", stdout)
	}
}

// TestRealGlassStaticDeclarationsAreCovered 用本机 3.27.22 glass bundle 验证
// static typeName 声明都被覆盖正则在册,且完整提取快照中存在同名字段类型。
// 默认跳过;显式设置 REAL_CURSOR_GLASS_BUNDLE 和 FULL_PROTOCOL_SNAPSHOT 后运行。
func TestRealGlassStaticDeclarationsAreCovered(t *testing.T) {
	glass := os.Getenv("REAL_CURSOR_GLASS_BUNDLE")
	full := os.Getenv("FULL_PROTOCOL_SNAPSHOT")
	if glass == "" || full == "" {
		t.Skip("set REAL_CURSOR_GLASS_BUNDLE and FULL_PROTOCOL_SNAPSHOT to run the real-bundle probe")
	}
	data, err := os.ReadFile(glass)
	if err != nil {
		t.Fatal(err)
	}
	text := stripJSLineContinuations(string(data))
	matches := typeNameDeclarationRe.FindAllStringSubmatch(text, -1)
	if len(matches) == 0 {
		t.Fatal("no static/this typeName declarations found")
	}
	staticNames := make(map[string]bool)
	for _, match := range matches {
		if !strings.HasPrefix(match[0], "static") {
			continue
		}
		name := strings.TrimSpace(match[1])
		staticNames[name] = true
		if !typeNameDeclarationRe.MatchString(match[0]) {
			t.Fatalf("static declaration %s is not covered", name)
		}
	}
	if len(staticNames) == 0 {
		t.Fatal("no static typeName declarations found in glass bundle")
	}
	parser := protoparse.Parser{ImportPaths: []string{full}}
	files, err := parser.ParseFiles("agent_v1.proto", "aiserver_v1.proto", "origin_v1.proto", "anyrun_v1.proto", "git_forge_v1.proto", "internapi_v1.proto")
	if err != nil {
		t.Fatal(err)
	}
	seen := make(map[string]bool)
	for _, file := range files {
		for _, message := range file.GetMessageTypes() {
			seen[message.GetFullyQualifiedName()] = true
		}
	}
	for name := range staticNames {
		if !seen[name] {
			t.Fatalf("static declaration %s is missing from the full snapshot", name)
		}
	}
}

func TestCrossPackageTypeCollisionKeepsQualifiedReference(t *testing.T) {
	agentRule := Message{
		TypeName: "agent.v1.CursorRule", VarName: "AgentRule", Package: "agent.v1", ShortName: "CursorRule",
		Fields: []Field{
			{No: 1, Name: "full_path", Kind: "scalar", T: 9},
			{No: 2, Name: "content", Kind: "scalar", T: 9},
		},
	}
	localRule := Message{
		TypeName: "aiserver.v1.CursorRule", VarName: "LocalRule", Package: "aiserver.v1", ShortName: "CursorRule",
		Fields: []Field{
			{No: 1, Name: "name", Kind: "scalar", T: 9},
			{No: 3, Name: "body", Kind: "scalar", T: 9, Opt: true},
		},
	}
	ready := Message{
		TypeName: "aiserver.v1.RunInferenceRunReady", VarName: "Ready", Package: "aiserver.v1", ShortName: "RunInferenceRunReady",
		Fields: []Field{{No: 6, Name: "non_file_rules", Kind: "message", T: "agent.v1.CursorRule", Repeated: true}},
	}
	messages := []Message{localRule, agentRule, ready}
	resolver := newTypeResolver(messages, nil, nil, nil)
	output := t.TempDir()
	if err := generateProtos(messages, nil, resolver, output); err != nil {
		t.Fatal(err)
	}
	body, err := os.ReadFile(filepath.Join(output, "aiserver_v1.proto"))
	if err != nil {
		t.Fatal(err)
	}
	text := string(body)
	for _, expected := range []string{
		`import "agent_v1.proto";`,
		"repeated agent.v1.CursorRule non_file_rules = 6;",
	} {
		if !strings.Contains(text, expected) {
			t.Fatalf("cross-package collision was flattened incorrectly:\n%s", text)
		}
	}
	if err := validateGeneratedProtos(output, nil); err != nil {
		t.Fatal(err)
	}
}
