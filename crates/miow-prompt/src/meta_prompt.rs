use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{ConstantInfo, ContextData, DesignTokenInfo, SchemaInfo, SymbolInfo, TypeInfo};

/// Meta-prompt generator - creates comprehensive, copy-paste ready prompts
pub struct MetaPromptGenerator;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetaPromptConfig {
    pub include_full_code: bool,
    pub include_style_guide: bool,
    pub include_implementation_plan: bool,
    pub max_examples_per_type: usize,
    pub token_budget: Option<usize>,
}

impl Default for MetaPromptConfig {
    fn default() -> Self {
        Self {
            include_full_code: true,
            include_style_guide: true,
            include_implementation_plan: true,
            max_examples_per_type: 5,
            token_budget: Some(16000),
        }
    }
}

impl MetaPromptGenerator {
    /// Generate a comprehensive meta-prompt
    pub fn generate(
        user_request: &str,
        context: &ContextData,
        project_info: Option<&str>,  
        config: MetaPromptConfig,
    ) -> Result<String> {
        let mut prompt = String::new();
        
        // ===== HEADER =====
        prompt.push_str(&Self::build_header(user_request, project_info));
        
        // ===== CONSTRAINTS =====
        prompt.push_str(&Self::build_constraints());
        
        // ===== EXISTING CONTEXT =====
        prompt.push_str(&Self::build_existing_context(context, &config));
        
        // ===== STYLE GUIDE =====
        if config.include_style_guide {
            prompt.push_str(&Self::build_style_guide(context));
        }
        
        // ===== IMPLEMENTATION PLAN =====
        if config.include_implementation_plan {
            prompt.push_str(&Self::build_implementation_plan(user_request, context));
        }
        
        // ===== EXECUTION INSTRUCTIONS =====
        prompt.push_str(&Self::build_execution_instructions());
        
        Ok(prompt)
    }
    
    fn build_header(user_request: &str, project_info: Option<&str>) -> String {
        let mut header = format!("# TASK: {}\n\n", user_request);
        
        if let Some(info) = project_info {
            header.push_str(&format!("## PROJECT CONTEXT\n{}\n\n", info));
        }
        
        header
    }
    
    fn build_constraints() -> String {
        r#"## CONSTRAINTS ⚠️

> **CRITICAL RULES - MUST FOLLOW**
> 
> 1. **REUSE EXISTING CODE**: You MUST use the existing code provided below. Do NOT create new implementations if they already exist.
> 2. **FOLLOW STYLE**: Match the exact coding style, naming conventions, and patterns shown in the existing codebase.
> 3. **USE DESIGN TOKENS**: Use the exact color values, spacing, and design tokens defined below. Do NOT use arbitrary values.
> 4. **IMPORT CORRECTLY**: Use the exact import paths shown for each component/utility.
> 5. **TYPE SAFETY**: Use the existing type definitions. Do NOT create duplicate types.

"#.to_string()
    }
    
    fn build_existing_context(context: &ContextData, config: &MetaPromptConfig) -> String {
        let mut ctx = String::from("## EXISTING CODEBASE CONTEXT 📚\n\n");
        ctx.push_str("This section contains ALL relevant code from the existing codebase. Use these as building blocks.\n\n");
        
        // Components/Symbols - use relevant_symbols
        if !context.relevant_symbols.is_empty() {
            ctx.push_str("### Components & Functions\n\n");
            for (i, symbol) in context.relevant_symbols.iter().take(config.max_examples_per_type).enumerate() {
                ctx.push_str(&Self::format_symbol(symbol, i + 1));
            }
            ctx.push('\n');
        }
        
        // Types
        if !context.types.is_empty() {
            ctx.push_str("### Type Definitions\n\n");
            for (i, type_info) in context.types.iter().take(config.max_examples_per_type).enumerate() {
                ctx.push_str(&Self::format_type(type_info, i + 1));
            }
            ctx.push('\n');
        }
        
        // Constants
        if !context.constants.is_empty() {
            ctx.push_str("### Constants & Configuration\n\n");
            for (i, constant) in context.constants.iter().take(config.max_examples_per_type).enumerate() {
                ctx.push_str(&Self::format_constant(constant, i + 1));
            }
            ctx.push('\n');
        }
        
        // Design Tokens
        if !context.design_tokens.is_empty() {
            ctx.push_str("### Design Tokens 🎨\n\n");
            ctx.push_str("Use these EXACT values for styling:\n\n");
            
            // Group by type
            let colors: Vec<_> = context.design_tokens.iter()
                .filter(|t| t.token_type.contains("Color"))
                .collect();
            let spacing: Vec<_> = context.design_tokens.iter()
                .filter(|t| t.token_type.contains("Spacing") || t.token_type.contains("Size"))
                .collect();
            
            if !colors.is_empty() {
                ctx.push_str("**Colors:**\n");
                for color in colors.iter().take(10) {
                    ctx.push_str(&format!("- `{}`: `{}`\n", color.name, color.value));
                }
                ctx.push('\n');
            }
            
            if !spacing.is_empty() {
                ctx.push_str("**Spacing/Sizes:**\n");
                for space in spacing.iter().take(10) {
                    ctx.push_str(&format!("- `{}`: `{}`\n", space.name, space.value));
                }
                ctx.push('\n');
            }
        }
        
        // Schemas
        if !context.schemas.is_empty() {
            ctx.push_str("### Validation Schemas\n\n");
            for (i, schema) in context.schemas.iter().take(config.max_examples_per_type).enumerate() {
                ctx.push_str(&Self::format_schema(schema, i + 1));
            }
            ctx.push('\n');
        }
        
        ctx
    }
    
    fn format_symbol(symbol: &SymbolInfo, index: usize) -> String {
        format!(
            "#### {}. `{}` ({})\n\
            **File**: `{}`\n\
            **Import**: See file path above\n\n\
            ```\n{}\n```\n\n",
            index, symbol.name, symbol.kind, symbol.file_path, symbol.content
        )
    }
    
    fn format_type(type_info: &TypeInfo, index: usize) -> String {
        format!(
            "#### {}. `{}`\n\n\
            ```\n{}\n```\n\n",
            index, type_info.name, type_info.definition
        )
    }
    
    fn format_constant(constant: &ConstantInfo, index: usize) -> String {
        format!(
            "{}. `{}` = `{}` (Category: {})\n",
            index, constant.name, constant.value, constant.category
        )
    }
    
    fn format_schema(schema: &SchemaInfo, index: usize) -> String {
        format!(
            "#### {}. `{}` ({})\n\n\
            ```\n{}\n```\n\n",
            index, schema.name, schema.schema_type, schema.definition
        )
    }
    
    fn build_style_guide(context: &ContextData) -> String {
        let mut guide = String::from("## STYLE GUIDE 📐\n\n");
        guide.push_str("Extracted patterns from the existing codebase. Your code MUST match this style:\n\n");
        
        // Extract patterns from symbols
        let mut patterns = vec![];
        
        // Detect common patterns from relevant_symbols
        let has_hooks = context.relevant_symbols.iter().any(|s| s.content.contains("useState") || s.content.contains("useEffect"));
        let has_arrow_functions = context.relevant_symbols.iter().any(|s| s.content.contains("=>"));
        let has_result_type = context.relevant_symbols.iter().any(|s| s.content.contains("Result<"));
        let has_option_type = context.relevant_symbols.iter().any(|s| s.content.contains("Option<"));
        
        if has_hooks {
            patterns.push("- **React Hooks**: Use functional components with hooks (useState, useEffect, etc.)");
        }
        if has_arrow_functions {
            patterns.push("- **Arrow Functions**: Use ES6 arrow function syntax `() => {}`");
        }
        if has_result_type {
            patterns.push("- **Error Handling (Rust)**: Use `Result<T, E>` for error handling");
        }
        if has_option_type {
            patterns.push("- **Null Safety (Rust)**: Use `Option<T>` instead of null");
        }
        
        // Naming convention detection
        let camel_case = context.relevant_symbols.iter().any(|s| {
            s.name.chars().next().map(|c| c.is_lowercase()).unwrap_or(false) && s.name.contains(char::is_uppercase)
        });
        let pascal_case = context.relevant_symbols.iter().any(|s| {
            s.name.chars().next().map(|c| c.is_uppercase()).unwrap_or(false)
        });
        let snake_case = context.relevant_symbols.iter().any(|s| s.name.contains('_'));
        
        if camel_case {
            patterns.push("- **Naming**: camelCase for variables and functions");
        }
        if pascal_case {
            patterns.push("- **Naming**: PascalCase for components and types");
        }
        if snake_case {
            patterns.push("- **Naming**: snake_case detected (Rust/Python style)");
        }
        
        if patterns.is_empty() {
            guide.push_str("*(No specific style patterns detected)*\n\n");
        } else {
            for pattern in patterns {
                guide.push_str(&format!("{}\n", pattern));
            }
            guide.push('\n');
        }
        
        guide
    }
    
    fn build_implementation_plan(user_request: &str, context: &ContextData) -> String {
        let mut plan = String::from("## IMPLEMENTATION PLAN 📋\n\n");
        plan.push_str("Follow these steps in order:\n\n");
        
        let mut step = 1;
        
        // Step 1: Imports
        if !context.relevant_symbols.is_empty() || !context.types.is_empty() {
            plan.push_str(&format!(
                "{}. **Import existing code**\n   - Import the components, types, and utilities listed above\n   - Use the exact file paths shown\n\n",
                step
            ));
            step += 1;
        }
        
        // Step 2: Types
        if !context.types.is_empty() {
            plan.push_str(&format!(
                "{}. **Use existing types**\n   - Do NOT create duplicate type definitions\n   - Extend existing types if needed\n\n",
                step
            ));
            step += 1;
        }
        
        // Step 3: Main implementation
        plan.push_str(&format!(
            "{}. **Implement {}\n**   - Follow the examples from existing code\n   - Reuse helper functions and utilities\n   - Match the coding style shown above\n\n",
            step, user_request
        ));
        step += 1;
        
        // Step 4: Styling
        if !context.design_tokens.is_empty() {
            plan.push_str(&format!(
                "{}. **Apply styling**\n   - Use design tokens listed above\n   - Do NOT use hardcoded values\n\n",
                step
            ));
            step += 1;
        }
        
        // Step 5: Validation
        if !context.schemas.is_empty() {
            plan.push_str(&format!(
                "{}. **Add validation**\n   - Use existing validation schemas\n   - Follow the same schema patterns\n\n",
                step
            ));
            step += 1;
        }
        
        plan.push_str(&format!(
            "{}. **Test and verify**\n   - Ensure imports work\n   - Check type safety\n   - Verify styling matches design tokens\n\n",
            step
        ));
        
        plan
    }
    
    fn build_execution_instructions() -> String {
        r#"## EXECUTION INSTRUCTIONS 🚀

You are now ready to implement the requested feature. Remember:

1. **START** by importing the existing code shown above
2. **REUSE** components, utilities, and helpers instead of creating new ones
3. **FOLLOW** the exact style and patterns from the existing codebase
4. **USE** the design tokens for all styling (colors, spacing, etc.)
5. **REFER** back to the code examples above when in doubt

Begin your implementation now. Write complete, production-ready code that integrates seamlessly with the existing codebase.

"#.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    
    #[test]
    fn test_meta_prompt_generation() {
        let context = ContextData {
            relevant_symbols: vec![],
            similar_symbols: vec![],
            types: vec![],
            constants: vec![],
            design_tokens: vec![],
            schemas: vec![],
            common_imports: vec![],
        };
        
        let config = MetaPromptConfig::default();
        let prompt = MetaPromptGenerator::generate(
            "Create a login page",
            &context,
            Some("TypeScript + React"),
            config,
        ).unwrap();
        
        assert!(prompt.contains("# TASK"));
        assert!(prompt.contains("CONSTRAINTS"));
    }
}
