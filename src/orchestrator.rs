use anyhow::Result;
use miow_analyzer::ContextAnalyzer;
use miow_graph::KnowledgeGraph;
use miow_llm::{ContextItem, GatheredContext, LLMProvider, Message, Role};
use miow_prompt::{
    ConstantInfo, ContextData, DesignTokenInfo, PromptGenerator, PromptRequest, SchemaInfo,
    SymbolInfo, TypeInfo,
};
use miow_vector::VectorStore;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Arc;
use tracing::{info, warn};
use crate::llm::{LLMProvider, LLMResponse};

/// Orchestrator that ties together all the components with LLM-powered context gathering
pub struct MiowOrchestrator {
    graph: Arc<KnowledgeGraph>,
    analyzer: ContextAnalyzer,
    prompt_generator: PromptGenerator,
    llm: Option<Arc<dyn LLMProvider>>,
    vector_store: Option<Arc<VectorStore>>,
}

impl MiowOrchestrator {
    pub fn new(db_path: &str) -> Result<Self> {
        Ok(Self {
            graph: Arc::new(KnowledgeGraph::new(db_path)?),
            analyzer: ContextAnalyzer::new(),
            prompt_generator: PromptGenerator::new(),
            llm: None,
            vector_store: None,
        })
    }

    /// Create orchestrator with LLM provider
    pub fn with_llm(mut self, llm: Box<dyn LLMProvider>) -> Self {
        self.llm = Some(Arc::from(llm));
        self
    }

    /// Attach a vector store for semantic search
    pub fn with_vector_store(mut self, store: Arc<VectorStore>) -> Self {
        self.vector_store = Some(store);
        self
    }

    /// Generate a context-aware prompt from a user request with advanced LLM-powered analysis
    pub async fn generate_context_prompt(&self, user_prompt: &str) -> Result<String> {
        info!("Generating context-aware prompt for: {}", user_prompt);

        let analyzed = self.analyzer.analyze_prompt(user_prompt);

        // Step 1: Analyze prompt with LLM if available, otherwise use basic analyzer
        let intent_analysis = if let Some(ref llm) = self.llm {
            // Create a new InteractiveLLM with the LLM provider
            // Note: We need to use the LLM directly since InteractiveLLM takes ownership
            let messages = vec![
                Message {
                    role: Role::System,
                    content: r#"You are an expert code analyst. Analyze the user's request and identify the main intent.
Respond with just the intent in one word or short phrase (e.g., "create_component", "create_page", "add_feature", "fix_bug")."#.to_string(),
                },
                Message {
                    role: Role::User,
                    content: user_prompt.to_string(),
                },
            ];

            match llm.generate_with_context(messages).await {
                Ok(response) => {
                    let intent = response.content.trim().to_string();
                    info!("LLM intent analysis: {}", intent);
                    intent
                }
                Err(e) => {
                    warn!(
                        "LLM intent analysis failed: {}, falling back to basic analyzer",
                        e
                    );
                    format!("{:?}", analyzed.intent)
                }
            }
        } else {
            format!("{:?}", analyzed.intent)
        };

        // Step 2: Generate search queries using LLM
        let search_queries = if let Some(ref llm) = self.llm {
            let system_prompt = format!(
                r#"Given the user's request and intent, generate 3-5 search queries to find relevant code.
Intent: {}
User request: {}

Generate queries that would find:
- Similar components/functions
- Helper utilities
- Type definitions
- Design tokens

Respond with a JSON array of strings."#,
                intent_analysis, user_prompt
            );

            match llm.generate(&system_prompt).await {
                Ok(response) => {
                    match serde_json::from_str::<Vec<String>>(&response.content) {
                        Ok(queries) => {
                            info!("Generated {} search queries", queries.len());
                            queries
                        }
                        Err(_) => {
                            // Fallback: extract queries from response text
                            let queries: Vec<String> = response
                                .content
                                .lines()
                                .filter_map(|line| {
                                    let line = line.trim();
                                    if line.starts_with('-')
                                        || line
                                            .chars()
                                            .next()
                                            .map(|c| c.is_ascii_digit())
                                            .unwrap_or(false)
                                    {
                                        Some(
                                            line.trim_start_matches(|c: char| {
                                                c.is_ascii_digit()
                                                    || c == '-'
                                                    || c == '.'
                                                    || c.is_whitespace()
                                            })
                                            .to_string(),
                                        )
                                    } else {
                                        None
                                    }
                                })
                                .take(5)
                                .collect();
                            if !queries.is_empty() {
                                queries
                            } else {
                                analyzed.keywords.clone()
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!("Failed to generate search queries: {}, using keywords", e);
                    analyzed.keywords.clone()
                }
            }
        } else {
            analyzed.keywords.clone()
        };

        let refined_queries = self.refine_keywords(&search_queries);
        let search_queries = if refined_queries.is_empty() {
            if search_queries.is_empty() {
                vec![user_prompt.to_string()]
            } else {
                search_queries
            }
        } else {
            refined_queries
        };

        let keyword_pool = {
            let refined = self.refine_keywords(&analyzed.keywords);
            if refined.is_empty() {
                vec![user_prompt.to_string()]
            } else {
                refined
            }
        };

        // Step 3: Gather comprehensive context using multiple search strategies
        let gathered_context = self
            .gather_comprehensive_context(user_prompt, &search_queries, &intent_analysis)
            .await?;

        // Step 4: Convert gathered context to prompt context format
        let mut context_data = self
            .convert_to_context_data(gathered_context, &keyword_pool, user_prompt)
            .await?;

        // Step 5: Generate multi-step implementation plan using LLM
        let implementation_plan = if let Some(llm) = &self.llm {
            match self
                .generate_implementation_plan(llm.as_ref(), user_prompt, &context_data, &intent_analysis)
                .await
            {
                Ok(plan) => plan,
                Err(err) => {
                    warn!(
                        "LLM implementation plan failed ({}). Falling back to basic plan.",
                        err
                    );
                    self.generate_basic_implementation_plan(&context_data, &intent_analysis)
                }
            }
        } else {
            self.generate_basic_implementation_plan(&context_data, &intent_analysis)
        };

        // Step 6: Generate the final comprehensive prompt
        let request = PromptRequest {
            original_prompt: user_prompt.to_string(),
            intent: intent_analysis,
            context: context_data,
            implementation_plan: Some(implementation_plan),
        };

        let generated = self.prompt_generator.generate(&request);
        Ok(generated.full_prompt)
    }

    /// Enhanced context-aware prompt generation with Universal Knowledge Graph
    /// This method uses ALL new components: Project Signature, Question Loop, Style Analysis, Meta-Prompt
    pub async fn generate_enhanced_prompt(
        &self,
        user_prompt: &str,
        project_root: &std::path::Path,
    ) -> Result<String> {
        info!("🚀 Starting Universal Knowledge Graph workflow...");

        // PHASE 1: Project Signature Detection
        info!("📋 Phase 1: Detecting project signature...");
        let project_signature = miow_core::ProjectSignature::detect(project_root)?;
        info!("✅ Detected: {}", project_signature.to_description());

        let project_language = format!("{:?}", project_signature.dominant_language);
        let framework = project_signature
            .framework
            .as_ref()
            .map(|f| format!("{:?}", f));

        // PHASE 2: Generate Critical Questions
        info!("❓ Phase 2: Generating language-specific critical questions...");
        let critical_questions = if let Some(ref llm) = self.llm {
            // Use LLM to generate questions
            miow_llm::generate_critical_questions(
                llm.as_ref(),
                user_prompt,
                &project_language,
                framework.as_deref(),
            )
            .await
            .unwrap_or_else(|e| {
                warn!("Failed to generate LLM questions: {}, using template", e);
                // Fallback: Use template questions from project signature
                project_signature
                    .get_question_templates()
                    .into_iter()
                    .enumerate()
                    .map(|(i, q)| miow_llm::CriticalQuestion {
                        question: q.clone(),
                        search_query: q.split_whitespace().last().unwrap_or("").to_string(),
                        expected_type: if q.contains("component") {
                            "component".to_string()
                        } else if q.contains("type") {
                            "type".to_string()
                        } else {
                            "function".to_string()
                        },
                        priority: if i == 0 {
                            miow_llm::Priority::Critical
                        } else {
                            miow_llm::Priority::High
                        },
                    })
                    .collect()
            })
        } else {
            // No LLM: use template questions
            project_signature
                .get_question_templates()
                .into_iter()
                .enumerate()
                .map(|(i, q)| miow_llm::CriticalQuestion {
                    question: q.clone(),
                    search_query: q.split_whitespace().last().unwrap_or("").to_string(),
                    expected_type: "unknown".to_string(),
                    priority: if i == 0 {
                        miow_llm::Priority::Critical
                    } else {
                        miow_llm::Priority::Medium
                    },
                })
                .collect()
        };

        info!("Generated {} critical questions", critical_questions.len());

        // PHASE 3: Execute Question Loop with Rollback
        info!("🔄 Phase 3: Executing question loop with search-verify-retry...");
        let question_answers = if let Some(ref llm) = self.llm {
            let question_loop = miow_llm::QuestionLoop::new(
                llm.clone(),
                self.vector_store.clone(),
                self.graph.clone(),
            );

            question_loop
                .execute_questions(critical_questions)
                .await
                .unwrap_or_else(|e| {
                    warn!("Question loop failed: {}, using basic search", e);
                    Vec::new()
                })
        } else {
            warn!("No LLM available for question loop, skipping");
            Vec::new()
        };

        info!("✅ Question loop completed with {} answers", question_answers.len());

        // PHASE 4: Gather Context (enhanced with question answers)
        info!("📚 Phase 4: Gathering comprehensive context...");
        let analyzed = self.analyzer.analyze_prompt(user_prompt);
        let search_queries = analyzed.keywords.clone();
        let intent = format!("{:?}", analyzed.intent);

       let mut gathered_context = self
            .gather_comprehensive_context(user_prompt, &search_queries, &intent)
            .await?;

        // Merge question answers into gathered context
        for answer in question_answers {
            for symbol in answer.symbols {
                let item = miow_llm::ContextItem {
                    name: symbol.name.clone(),
                    kind: symbol.kind.clone(),
                    content: symbol.content.clone(),
                    file_path: symbol.file_path.clone(),
                    relevance_score: answer.confidence,
                };

                // Add to appropriate category
                if symbol.kind.contains("component") {
                    gathered_context.components.push(item);
                } else if symbol.kind.contains("type") {
                    gathered_context.types.push(item);
                } else if symbol.kind.contains("schema") {
                    gathered_context.schemas.push(item);
                } else {
                    gathered_context.helpers.push(item);
                }
            }
        }

        // PHASE 5: Convert to ContextData
        let mut context_data = self
            .convert_to_context_data(gathered_context, &search_queries, user_prompt)
            .await?;

        info!(
            "Gathered: {} relevant symbols, {} types, {} tokens",
            context_data.relevant_symbols.len(),
            context_data.types.len(),
            context_data.design_tokens.len()
        );

        // PHASE 6: Generate Meta-Prompt (copy-paste ready)
        info!("📝 Phase 6: Generating meta-prompt...");
        let config = miow_prompt::MetaPromptConfig {
            include_full_code: true,
            include_style_guide: true,
            include_implementation_plan: true,
            max_examples_per_type: 5,
            token_budget: Some(16000),
        };

        // 5. Deduplicate and Prune Context
        info!("✂️ Optimizing context...");
        miow_prompt::DeduplicationEngine::deduplicate(&mut context_data);
        
        if let Some(budget) = config.token_budget {
            let pruner = miow_prompt::SmartPruner::new(budget);
            pruner.prune(&mut context_data);
        }

        // 6. Generate Meta-Prompt
        info!("📝 Generating meta-prompt...");
        let project_info = project_signature.to_description(); // Define project_info here
        let prompt = miow_prompt::MetaPromptGenerator::generate(
            user_prompt,
            &context_data,
            Some(&project_info),
            config,
        )?;

        info!("✅ Universal Knowledge Graph workflow complete!");

        Ok(prompt)
    }

    /// Gather comprehensive context from codebase
    async fn gather_comprehensive_context(
        &self,
        _user_prompt: &str,
        search_queries: &[String],
        intent: &str,
    ) -> Result<GatheredContext> {
        info!("Gathering comprehensive context...");

        let mut gathered = GatheredContext {
            components: Vec::new(),
            helpers: Vec::new(),
            types: Vec::new(),
            design_tokens: Vec::new(),
            constants: Vec::new(),
            schemas: Vec::new(),
            similar_implementations: Vec::new(),
        };

        // Explicitly search for common UI primitives
        let ui_primitives = vec!["Button", "Input", "InputBox", "Form", "BaseButton", "DateInput", "PhoneNumberInput"];
        for primitive in &ui_primitives {
            if let Ok(results) = self.graph.search_symbols(primitive) {
                for result in results {
                    let name_lower = result.name.to_lowercase();
                    if name_lower.contains(&primitive.to_lowercase()) {
                        let relevance = if result.name == *primitive || result.name.contains(primitive) {
                            0.95 // High relevance for exact matches
                        } else {
                            0.7
                        };

                        let item = ContextItem {
                            name: result.name.clone(),
                            kind: result.kind.clone(),
                            content: result.content.clone(),
                            file_path: result.file_path.clone(),
                            relevance_score: relevance,
                        };
                        gathered.components.push(item);
                    }
                }
            }
        }

        // Search for components using queries
        for query in search_queries {
            let results = self.graph.search_symbols(query)?;
            for result in results {
                let kind_lower = result.kind.to_lowercase();
                let name_lower = result.name.to_lowercase();
                let relevance = self.calculate_relevance(&result.name, &result.kind, query, intent);

                // Boost relevance for UI primitives
                let relevance = if ui_primitives.iter().any(|p| name_lower.contains(&p.to_lowercase())) {
                    (relevance + 0.3).min(1.0)
                } else {
                    relevance
                };

                let item = ContextItem {
                    name: result.name.clone(),
                    kind: result.kind.clone(),
                    content: result.content.clone(),
                    file_path: result.file_path.clone(),
                    relevance_score: relevance,
                };

                if kind_lower.contains("component")
                    || (kind_lower.contains("function")
                        && result
                            .name
                            .chars()
                            .next()
                            .map(|c| c.is_uppercase())
                            .unwrap_or(false))
                {
                    gathered.components.push(item);
                } else if kind_lower.contains("function")
                    || kind_lower.contains("helper")
                    || kind_lower.contains("util")
                {
                    gathered.helpers.push(item);
                }
            }
        }

        // Find similar implementations based on intent
        if intent.contains("Component") || intent.contains("component") {
            let components = self.graph.find_symbols_by_kind("Component")?;
            for comp in components.into_iter().take(5) {
                gathered.similar_implementations.push(ContextItem {
                    name: comp.name,
                    kind: comp.kind,
                    content: comp.content,
                    file_path: comp.file_path,
                    relevance_score: 0.8,
                });
            }
        }

        // Find design tokens
        for query in search_queries {
            let tokens = self.graph.find_design_tokens(query)?;
            for token in tokens {
                gathered.design_tokens.push(ContextItem {
                    name: token.name,
                    kind: token.token_type,
                    content: token.value.clone(),
                    file_path: token.file_path,
                    relevance_score: 0.7,
                });
            }
        }

        // Find type definitions
        for query in search_queries {
            match self.graph.find_type_definitions(query) {
                Ok(types) => {
                    for type_def in types {
                        gathered.types.push(ContextItem {
                            name: type_def.name,
                            kind: type_def.kind,
                            content: type_def.definition,
                            file_path: type_def.file_path,
                            relevance_score: 0.8,
                        });
                    }
                }
                Err(_) => {} // Ignore errors, continue searching
            }
        }

        // Find constants
        for query in search_queries {
            match self.graph.find_constants(query) {
                Ok(constants) => {
                    for constant in constants {
                        gathered.constants.push(ContextItem {
                            name: constant.name,
                            kind: constant.category,
                            content: constant.value,
                            file_path: constant.file_path,
                            relevance_score: 0.6,
                        });
                    }
                }
                Err(_) => {} // Ignore errors, continue searching
            }
        }

        // Find schemas
        for query in search_queries {
            match self.graph.find_schemas(query) {
                Ok(schemas) => {
                    for schema in schemas {
                        gathered.schemas.push(ContextItem {
                            name: schema.name,
                            kind: schema.schema_type,
                            content: schema.definition,
                            file_path: schema.file_path,
                            relevance_score: 0.7,
                        });
                    }
                }
                Err(_) => {} // Ignore errors, continue searching
            }
        }

        // Sort by relevance and limit
        gathered.components.sort_by(|a, b| {
            b.relevance_score
                .partial_cmp(&a.relevance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        gathered.helpers.sort_by(|a, b| {
            b.relevance_score
                .partial_cmp(&a.relevance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        gathered.components.truncate(15);
        gathered.helpers.truncate(15);
        gathered.types.truncate(10);
        gathered.design_tokens.truncate(20);
        gathered.constants.truncate(10);
        gathered.schemas.truncate(5);
        gathered.similar_implementations.truncate(5);

        info!(
            "Gathered context: {} components, {} helpers, {} types, {} tokens",
            gathered.components.len(),
            gathered.helpers.len(),
            gathered.types.len(),
            gathered.design_tokens.len()
        );

        Ok(gathered)
    }

    /// Calculate relevance score for a symbol
    fn calculate_relevance(&self, name: &str, kind: &str, query: &str, intent: &str) -> f32 {
        let mut score = 0.5;

        // Name match
        let name_lower = name.to_lowercase();
        let query_lower = query.to_lowercase();
        if name_lower.contains(&query_lower) {
            score += 0.3;
        }

        // Kind match with intent
        let kind_lower = kind.to_lowercase();
        let intent_lower = intent.to_lowercase();
        if intent_lower.contains("component") && kind_lower.contains("component") {
            score += 0.2;
        }

        if score > 1.0f32 {
            1.0f32
        } else {
            score
        }
    }

    /// Convert gathered context to prompt context format
    async fn convert_to_context_data(
        &self,
        gathered: GatheredContext,
        keywords: &[String],
        user_prompt: &str,
    ) -> Result<ContextData> {
        let mut relevant_symbols: Vec<SymbolInfo> = gathered
            .components
            .iter()
            .chain(gathered.helpers.iter())
            .map(|item| SymbolInfo {
                name: item.name.clone(),
                kind: item.kind.clone(),
                content: item.content.clone(),
                file_path: item.file_path.clone(),
                start_line: 0,
                end_line: 0,
            })
            .collect();

        let similar_symbols: Vec<SymbolInfo> = gathered
            .similar_implementations
            .iter()
            .map(|item| SymbolInfo {
                name: item.name.clone(),
                kind: item.kind.clone(),
                content: item.content.clone(),
                file_path: item.file_path.clone(),
                start_line: 0,
                end_line: 0,
            })
            .collect();

        // PRIMARY: Use vector search for semantic similarity (MOST IMPORTANT!)
        // Vector embeddings capture semantic meaning, not just keyword matches
        let mut vector_symbols_with_scores = Vec::new();
        if let Some(store) = &self.vector_store {
            match store.search_similar(user_prompt, 30).await {
                Ok(results) => {
                    info!("🔍 Vector search found {} semantically similar symbols", results.len());
                    for res in results {
                        vector_symbols_with_scores.push((
                            res.score, // Semantic similarity score from vector search
                            SymbolInfo {
                                name: res.symbol.name,
                                kind: res.symbol.kind,
                                content: res.symbol.content,
                                file_path: res.symbol.file_path,
                                start_line: 0,
                                end_line: 0,
                            },
                        ));
                    }
                }
                Err(err) => {
                    warn!("Vector search failed: {}, using text search only", err);
                }
            }
        }

        // Combine: Vector results FIRST (semantic), then text search as supplement
        let mut all_symbols: Vec<(f32, SymbolInfo)> = vector_symbols_with_scores;
        
        // Add text search results with lower base score
        for symbol in relevant_symbols {
            let key = format!("{}::{}", symbol.file_path, symbol.name);
            // Only add if not already in vector results (dedupe)
            if !all_symbols.iter().any(|(_, s)| format!("{}::{}", s.file_path, s.name) == key) {
                all_symbols.push((0.0, symbol)); // Lower priority than vector results
            }
        }

        // Rank with vector results getting HIGH priority (semantic similarity > keyword matching)
        let relevant_symbols = self.rank_symbols_with_vector_priority(
            all_symbols,
            keywords,
            user_prompt,
            15,
        );
        let similar_symbols = self.rank_symbols(similar_symbols, keywords, user_prompt, 5);

        let design_tokens = self.collect_design_tokens(&gathered);
        let types = self.collect_type_info(&gathered, 10);
        let constants = self.collect_constant_info(&gathered, 10);
        let schemas = self.collect_schema_info(&gathered, 8);

        Ok(ContextData {
            relevant_symbols,
            similar_symbols,
            design_tokens,
            common_imports: self.extract_common_imports(&gathered),
            types,
            constants,
            schemas,
        })
    }

    fn collect_design_tokens(&self, gathered: &GatheredContext) -> Vec<DesignTokenInfo> {
        let mut seen = HashSet::new();
        let mut tokens = Vec::new();

        for item in &gathered.design_tokens {
            if seen.insert(item.name.clone()) {
                tokens.push(DesignTokenInfo {
                    name: item.name.clone(),
                    value: item.content.clone(),
                    token_type: item.kind.clone(),
                });

                if tokens.len() >= 20 {
                    break;
                }
            }
        }

        tokens
    }

    fn collect_type_info(&self, gathered: &GatheredContext, limit: usize) -> Vec<TypeInfo> {
        let mut seen = HashSet::new();
        let mut items = Vec::new();

        for item in &gathered.types {
            if seen.insert(item.name.clone()) {
                items.push(TypeInfo {
                    name: item.name.clone(),
                    kind: item.kind.clone(),
                    definition: item.content.clone(),
                });

                if items.len() >= limit {
                    break;
                }
            }
        }

        items
    }

    fn collect_constant_info(&self, gathered: &GatheredContext, limit: usize) -> Vec<ConstantInfo> {
        let mut seen = HashSet::new();
        let mut items = Vec::new();

        for item in &gathered.constants {
            if seen.insert(item.name.clone()) {
                items.push(ConstantInfo {
                    name: item.name.clone(),
                    value: item.content.clone(),
                    category: item.kind.clone(),
                });

                if items.len() >= limit {
                    break;
                }
            }
        }

        items
    }

    fn collect_schema_info(&self, gathered: &GatheredContext, limit: usize) -> Vec<SchemaInfo> {
        let mut seen = HashSet::new();
        let mut items = Vec::new();

        for item in &gathered.schemas {
            if seen.insert(item.name.clone()) {
                items.push(SchemaInfo {
                    name: item.name.clone(),
                    schema_type: item.kind.clone(),
                    definition: item.content.clone(),
                });

                if items.len() >= limit {
                    break;
                }
            }
        }

        items
    }

    /// Rank symbols with vector search results getting priority
    /// Vector results already have semantic similarity scores, so we boost those
    fn rank_symbols_with_vector_priority(
        &self,
        symbols_with_scores: Vec<(f32, SymbolInfo)>,
        keywords: &[String],
        user_prompt: &str,
        limit: usize,
    ) -> Vec<SymbolInfo> {
        if symbols_with_scores.is_empty() {
            return Vec::new();
        }

        let keyword_lower: Vec<String> = keywords.iter().map(|k| k.to_lowercase()).collect();
        let prompt_lower = user_prompt.to_lowercase();

        let mut scored: Vec<(f32, SymbolInfo)> = symbols_with_scores
            .into_iter()
            .map(|(vector_score, symbol)| {
                // If vector_score > 0, this came from vector search (semantic similarity)
                // Boost it significantly - semantic similarity is more important than keyword matching
                let base_score = if vector_score > 0.0 {
                    // Vector search result: use semantic score as base, then add keyword bonus
                    vector_score * 10.0 // Scale up semantic similarity (0-1 range to 0-10)
                } else {
                    // Text search result: start from 0, rely on keyword matching
                    0.0
                };

                let keyword_score = self.score_symbol(&symbol, &keyword_lower, &prompt_lower);
                let final_score = base_score + keyword_score;
                (final_score, symbol)
            })
            .collect();

        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));

        let mut seen = HashSet::new();
        let mut ranked = Vec::new();
        for (score, symbol) in scored {
            let key = format!("{}::{}", symbol.file_path, symbol.name);
            if seen.insert(key) {
                ranked.push(symbol);
                if ranked.len() >= limit {
                    break;
                }
            }
        }

        ranked
    }

    fn rank_symbols(
        &self,
        symbols: Vec<SymbolInfo>,
        keywords: &[String],
        user_prompt: &str,
        limit: usize,
    ) -> Vec<SymbolInfo> {
        if symbols.is_empty() {
            return symbols;
        }

        let symbols_with_scores: Vec<(f32, SymbolInfo)> = symbols
            .into_iter()
            .map(|s| (0.0, s)) // No vector score for these
            .collect();

        self.rank_symbols_with_vector_priority(symbols_with_scores, keywords, user_prompt, limit)
    }

    fn score_symbol(&self, symbol: &SymbolInfo, keywords: &[String], prompt_lower: &str) -> f32 {
        let mut score = 0.0;
        let name_lower = symbol.name.to_lowercase();
        let file_lower = symbol.file_path.to_lowercase();
        let content_lower = symbol.content.to_lowercase();

        for keyword in keywords {
            if keyword.is_empty() {
                continue;
            }

            if name_lower.contains(keyword) {
                score += 3.0;
            }

            if file_lower.contains(keyword) {
                score += 2.0;
            }

            if content_lower.contains(keyword) {
                score += 1.0;
            }
        }

        if prompt_lower.contains("login")
            && (name_lower.contains("login")
                || file_lower.contains("login")
                || content_lower.contains("login"))
        {
            score += 4.0;
        }

        if prompt_lower.contains("auth")
            && (file_lower.contains("auth") || content_lower.contains("auth"))
        {
            score += 3.0;
        }

        if prompt_lower.contains("form") && content_lower.contains("form") {
            score += 1.0;
        }

        if symbol.kind.to_lowercase().contains("component") {
            score += 0.5;
        }

        score
    }

    fn refine_keywords(&self, keywords: &[String]) -> Vec<String> {
        const STOP_WORDS: [&str; 16] = [
            "component",
            "components",
            "page",
            "pages",
            "screen",
            "screens",
            "function",
            "functions",
            "make",
            "create",
            "build",
            "add",
            "new",
            "feature",
            "features",
            "please",
        ];

        let mut expanded = Vec::new();

        for keyword in keywords {
            let k = keyword.trim();
            if k.is_empty() {
                continue;
            }

            let lower = k.to_lowercase();
            if STOP_WORDS.contains(&lower.as_str()) {
                continue;
            }

            expanded.push(k.to_string());

            // Expand common UI component keywords
            let expanded_terms = self.expand_ui_keywords(&lower);
            expanded.extend(expanded_terms);
        }

        expanded
    }

    /// Expand keywords to include common UI component patterns
    fn expand_ui_keywords(&self, keyword: &str) -> Vec<String> {
        let mut expanded = Vec::new();

        // Map common terms to UI component names
        if keyword.contains("login") || keyword.contains("auth") || keyword.contains("sign") {
            expanded.push("Button".to_string());
            expanded.push("Input".to_string());
            expanded.push("InputBox".to_string());
            expanded.push("Form".to_string());
            expanded.push("BaseButton".to_string());
        }

        if keyword.contains("form") || keyword.contains("input") || keyword.contains("field") {
            expanded.push("InputBox".to_string());
            expanded.push("Input".to_string());
            expanded.push("DateInput".to_string());
            expanded.push("PhoneNumberInput".to_string());
        }

        if keyword.contains("button") || keyword.contains("submit") || keyword.contains("click") {
            expanded.push("Button".to_string());
            expanded.push("BaseButton".to_string());
        }

        // Always search for common UI primitives
        expanded.push("Button".to_string());
        expanded.push("Input".to_string());
        expanded.push("Form".to_string());

        expanded
    }

    /// Generate implementation plan using LLM
    async fn generate_implementation_plan(
        &self,
        llm: &dyn LLMProvider,
        user_prompt: &str,
        context: &ContextData,
        intent: &str,
    ) -> Result<String> {
        let system_prompt = r#"You are an expert software engineer. Analyze the user's request and the provided context from the codebase.
Generate a detailed, step-by-step implementation plan that:
1. Identifies which existing components, helpers, and utilities to reuse
2. Lists what needs to be created or modified
3. Specifies the order of implementation steps
4. Notes any design tokens, types, or constants to use
5. Includes code examples from similar implementations

Format the plan as a numbered list with clear steps. Be specific about what to reuse and what to create."#;

        let context_summary = format!(
            "Available components: {}\nAvailable helpers: {}\nDesign tokens: {}\nTypes: {}\nConstants: {}",
            context.relevant_symbols.len(),
            context.relevant_symbols.len(),
            context.design_tokens.len(),
            context.types.len(),
            context.constants.len(),
        );

        let user_message = format!(
            "User request: {}\nIntent: {}\n\nContext summary:\n{}\n\nGenerate a detailed implementation plan.",
            user_prompt, intent, context_summary
        );

        let messages = vec![
            Message {
                role: Role::System,
                content: system_prompt.to_string(),
            },
            Message {
                role: Role::User,
                content: user_message,
            },
        ];

        let response = llm.generate_with_context(messages).await?;
        Ok(response.content)
    }

    /// Generate basic implementation plan without LLM
    fn generate_basic_implementation_plan(&self, context: &ContextData, intent: &str) -> String {
        let mut plan = String::from("## Implementation Plan\n\n");

        if intent.contains("Component") {
            plan.push_str("1. Review similar existing components for patterns\n");
            plan.push_str("2. Identify reusable sub-components\n");
            plan.push_str("3. Use existing design tokens for styling\n");
            plan.push_str("4. Follow the same prop patterns as similar components\n");
            plan.push_str("5. Add proper TypeScript types\n");
        } else if intent.contains("Page") {
            plan.push_str("1. Reuse existing layout components\n");
            plan.push_str("2. Follow the same page structure pattern\n");
            plan.push_str("3. Use existing components for UI elements\n");
            plan.push_str("4. Apply consistent styling with design tokens\n");
        } else {
            plan.push_str("1. Review the provided context\n");
            plan.push_str("2. Identify reusable patterns and components\n");
            plan.push_str("3. Follow existing code conventions\n");
        }

        if !context.relevant_symbols.is_empty() {
            plan.push_str("\n### Components/Functions to Reuse:\n");
            for symbol in context.relevant_symbols.iter().take(10) {
                plan.push_str(&format!("- `{}` ({})\n", symbol.name, symbol.kind));
            }
        }

        plan
    }

    /// Extract common imports from gathered context
    fn extract_common_imports(&self, gathered: &GatheredContext) -> Vec<String> {
        use std::collections::HashMap;

        let mut import_counts: HashMap<String, usize> = HashMap::new();

        // Count imports from components and helpers
        for item in gathered.components.iter().chain(gathered.helpers.iter()) {
            // Try to extract imports from file path
            if let Some(import_path) = self.infer_import_path(&item.file_path) {
                *import_counts.entry(import_path).or_insert(0) += 1;
            }
        }

        // Get top 10 most common imports
        let mut imports: Vec<(String, usize)> = import_counts.into_iter().collect();
        imports.sort_by(|a, b| b.1.cmp(&a.1));
        imports.into_iter().take(10).map(|(path, _)| path).collect()
    }

    /// Infer import path from file path
    fn infer_import_path(&self, file_path: &str) -> Option<String> {
        // Remove common prefixes and extensions
        let path = file_path
            .trim_start_matches("./")
            .trim_start_matches("src/")
            .trim_end_matches(".ts")
            .trim_end_matches(".tsx")
            .trim_end_matches(".js")
            .trim_end_matches(".jsx");

        if path.is_empty() {
            return None;
        }

        // Convert to import path format
        let import_path = path.replace("\\", "/");
        Some(format!("'./{}'", import_path))
    }

    /// Get a reference to the knowledge graph
    pub fn graph(&self) -> &KnowledgeGraph {
        &self.graph
    }

    // Enhanced context gathering with smart selection
    async fn gather_smart_context(
        &self, 
        user_prompt: &str, 
        symbols: Vec<SymbolInfo>, 
        questions: &[String]
    ) -> Result<ContextData> {
        info!("Gathering smart context with LLM selection");

        // Step 1: Raw context gathering (existing logic)
        let raw_context = self.gather_comprehensive_context(user_prompt, &[], &[]).await?;

        // Step 2: LLM-powered context selection
        let selection_prompt = format!(
            "From these symbols, select the most relevant 10-15 for '{}'. Prioritize:
            - Direct matches to task (e.g., 'login' → auth components)
            - Framework-specific (Next.js: pages/routes; Rust: handlers/structs)
            - Common patterns (forms → Input/Button; API → routes)
            - High relevance score (>0.8)
            
            Symbols:
            {:?}
            
            Return JSON: {{ selected: [indices], reasons: {{index: reason}} }}",
            user_prompt, raw_context.relevant_symbols
        );

        let llm_response = self.llm.generate(&selection_prompt).await?;
        let selected_indices: Vec<usize> = serde_json::from_str(&llm_response.content)?;

        let selected_symbols: Vec<SymbolInfo> = selected_indices
            .iter()
            .filter_map(|&i| raw_context.relevant_symbols.get(i))
            .cloned()
            .collect();

        Ok(ContextData {
            relevant_symbols: selected_symbols,
            similar_symbols: raw_context.similar_symbols,
            design_tokens: raw_context.design_tokens,
            common_imports: raw_context.common_imports,
            types: raw_context.types,
            constants: raw_context.constants,
            schemas: raw_context.schemas,
        })
    }

    // LLM-powered prompt cleaning and variant generation
    async fn generate_cleaned_prompt(
        &self, 
        raw_prompt: &str, 
        task: &str, 
        signature: &ProjectSignature
    ) -> Result<(String, String)> {
        info!("Generating cleaned prompt variant using LLM");

        let cleaning_prompt = format!(
            "Clean and optimize this raw prompt for '{}':
            - Keep structure (TASK, CONTEXT, CONSTRAINTS, STYLE, PLAN)
            - Remove redundant/irrelevant code blocks
            - Prioritize relevant symbols for {}
            - Ensure framework consistency ({}: use App Router patterns)
            - Make concise (under 8k tokens) but comprehensive
            - Add COT for implementation
            
            Raw prompt:
            {}
            
            Return two variants:
            1. RAW_SYSTEM: Original with minor fixes
            2. CLEANED_LLM: Optimized for LLM generation",
            task, task, signature.framework, raw_prompt
        );

        let llm_response = self.llm.generate(&cleaning_prompt).await?;
        let cleaned_content = llm_response.content;

        // Parse response for variants (simple split for now; could use regex/JSON)
        let parts: Vec<&str> = cleaned_content.split("---").collect();
        let raw_system = if parts.len() > 0 { parts[0].trim().to_string() } else { raw_prompt.to_string() };
        let cleaned_llm = if parts.len() > 1 { parts[1].trim().to_string() } else { cleaned_content };

        Ok((raw_system, cleaned_llm))
    }

    // Autonomous multi-step agent workflow with LLM-driven decision making
    async fn generate_enhanced_prompt(&self, user_prompt: &str) -> Result<(String, String)> {
        info!("Starting autonomous multi-step agent workflow for '{}'", user_prompt);

        // Step 1: Detect project signature
        let signature = miow_core::ProjectSignature::detect(&self.root_path)?;

        // Step 2: Autonomous task analysis and planning (LLM decides everything)
        let task_plan = self.generate_task_plan(user_prompt, &signature).await?;

        // Step 3: Gather context based on autonomous plan
        let symbols = self.gather_autonomous_context(&task_plan, &signature).await?;

        // Step 4: Generate raw prompt with plan
        let raw_prompt = self.generate_raw_prompt_with_plan(user_prompt, &symbols, &signature, &task_plan)?;

        // Step 5: Clean and refine autonomously
        let (raw_variant, cleaned_variant) = self.generate_cleaned_prompt(&raw_prompt, user_prompt, &signature).await?;

        // Step 6: Add autonomous COT based on plan
        let cot_prompt = format!(
            "Based on this autonomous plan: {}\nGenerate Chain of Thought for '{}' in {} using {}.\nFocus on decisions made in the plan.",
            task_plan, user_prompt, signature.language, signature.framework
        );
        let cot_response = self.llm.generate(&cot_prompt).await?;
        let final_cleaned = format!("{}\n\n## AUTONOMOUS CHAIN OF THOUGHT\n{}", cleaned_variant, cot_response.content);

        Ok((raw_variant, final_cleaned))
    }

    // LLM-driven autonomous task planning (no hardcoded biases)
    async fn generate_task_plan(&self, user_prompt: &str, signature: &ProjectSignature) -> Result<String> {
        let plan_prompt = format!(
            "Autonomously analyze task '{}' in this {} project using {} framework.\n
            - Detect task requirements autonomously (e.g., if it needs file upload, look for cloud storage services in codebase)\n
            - Search codebase autonomously: What services/utilities exist? (e.g., scan for AWS, Cloudinary, multer imports)\n
            - Make own decisions: If service exists, plan to reuse; if not, plan to add\n
            - No biases: Adapt to detected patterns, suggest alternatives based on code\n
            - Output JSON: {{ requirements: ['req1'], existing_services: ['service1'], plan: 'detailed plan', decisions: ['decision1'] }}",
            user_prompt, signature.language, signature.framework
        );
        let plan_response = self.llm.generate(&plan_prompt).await?;
        Ok(plan_response.content)
    }

    // Autonomous context gathering based on plan
    async fn gather_autonomous_context(&self, task_plan: &str, signature: &ProjectSignature) -> Result<Vec<SymbolInfo>> {
        // Use LLM to select relevant symbols based on plan
        let context_prompt = format!(
            "Based on this plan: {}\nAutonomously select relevant symbols from the codebase for {} project.\n
            - Decide what symbols to include (e.g., for upload API, include file handlers, auth)\n
            - No hardcoded lists: Use own judgment\n
            - Return JSON: {{ selected_symbols: ['symbol1'], reasoning: ['why1'] }}",
            task_plan, signature.language
        );
        let context_response = self.llm.generate(&context_prompt).await?;
        // Parse and map to symbols (simplified; in practice, integrate with vector search)
        let selected: Vec<String> = serde_json::from_str(&context_response.content)?["selected_symbols"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect();
        // For now, return empty; integrate with actual symbol search
        Ok(vec![]) // TODO: Implement symbol filtering based on LLM selection
    }

    // Generate raw prompt with autonomous plan
    fn generate_raw_prompt_with_plan(&self, user_prompt: &str, symbols: &[SymbolInfo], signature: &ProjectSignature, plan: &str) -> Result<String> {
        let mut prompt = format!("# TASK: {}\n\n## PROJECT CONTEXT\n{}\n\n## AUTONOMOUS PLAN\n{}", user_prompt, signature.to_string(), plan);

        if !symbols.is_empty() {
            prompt += "\n\n## AUTONOMOUSLY SELECTED CONTEXT\n";
            for symbol in symbols {
                prompt += &format!("#### `{}` ({})\n**File**: `{}`\n```tsx\n{}\n```\n", symbol.name, symbol.kind, symbol.file_path, symbol.content);
            }
        }

        prompt += "\n\n## IMPLEMENTATION PLAN\nFollow the autonomous plan above, adapting to detected services.";

        Ok(prompt)
    }

    // Update main generation method to use multi-step
    pub async fn generate(&self, user_prompt: &str) -> Result<String> {
        let (raw, cleaned) = self.generate_enhanced_prompt(user_prompt).await?;
        
        // Log both variants
        info!("Generated raw prompt ({} chars) and cleaned LLM variant ({} chars)", raw.len(), cleaned.len());
        
        // Return cleaned variant as primary
        Ok(cleaned)
    }

    // Helper: Generate raw prompt (existing logic enhanced)
    fn generate_raw_prompt(&self, user_prompt: &str, context: &ContextData, signature: &ProjectSignature) -> Result<String> {
        // Existing raw prompt generation...
        let mut prompt = format!("# TASK: {}\n\n## PROJECT CONTEXT\n{}", user_prompt, signature.to_string());

        // Add intent-based sections
        if !context.relevant_symbols.is_empty() {
            prompt += "\n\n## SELECTED CONTEXT (Smart Selection)\n";
            for symbol in &context.relevant_symbols {
                prompt += &format!("#### `{}` ({})\n**File**: `{}`\n```tsx\n{}\n```\n", 
                    symbol.name, symbol.kind, symbol.file_path, symbol.content);
            }
        }

        // Add framework-specific guidance
        prompt += &format!("\n## FRAMEWORK GUIDANCE\nUse {} patterns: ", signature.framework);
        if signature.framework.contains("Next.js") {
            prompt += "App Router preferred, server components where applicable.";
        }

        prompt += "\n\n## IMPLEMENTATION PLAN\n1. Analyze selected context\n2. Reuse tagged components (UI: common-ui, validation: zod-schema)\n3. Follow detected style and types\n4. Test for framework compatibility";

        Ok(prompt)
    }
}
