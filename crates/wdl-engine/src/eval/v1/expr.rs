//! Implementation of an expression evaluator for 1.x WDL documents.

use std::cmp::Ordering;
use std::fmt::Write;
use std::iter::once;

use futures::FutureExt;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use ordered_float::Pow;
use wdl_analysis::Diagnostics;
use wdl_analysis::DiagnosticsConfig;
use wdl_analysis::Exceptable;
use wdl_analysis::diagnostics::Io;
use wdl_analysis::diagnostics::ambiguous_argument;
use wdl_analysis::diagnostics::argument_type_mismatch;
use wdl_analysis::diagnostics::cannot_access;
use wdl_analysis::diagnostics::cannot_coerce_to_string;
use wdl_analysis::diagnostics::cannot_index;
use wdl_analysis::diagnostics::comparison_mismatch;
use wdl_analysis::diagnostics::if_conditional_mismatch;
use wdl_analysis::diagnostics::index_type_mismatch;
use wdl_analysis::diagnostics::invalid_placeholder_option;
use wdl_analysis::diagnostics::logical_and_mismatch;
use wdl_analysis::diagnostics::logical_not_mismatch;
use wdl_analysis::diagnostics::logical_or_mismatch;
use wdl_analysis::diagnostics::map_key_not_primitive;
use wdl_analysis::diagnostics::missing_struct_members;
use wdl_analysis::diagnostics::multiple_type_mismatch;
use wdl_analysis::diagnostics::no_common_type;
use wdl_analysis::diagnostics::not_a_pair_accessor;
use wdl_analysis::diagnostics::not_a_previous_task_data_member;
use wdl_analysis::diagnostics::not_a_struct;
use wdl_analysis::diagnostics::not_a_struct_member;
use wdl_analysis::diagnostics::not_a_task_member;
use wdl_analysis::diagnostics::not_an_enum_choice;
use wdl_analysis::diagnostics::numeric_mismatch;
use wdl_analysis::diagnostics::too_few_arguments;
use wdl_analysis::diagnostics::too_many_arguments;
use wdl_analysis::diagnostics::type_mismatch;
use wdl_analysis::diagnostics::unknown_call_io;
use wdl_analysis::diagnostics::unknown_function;
use wdl_analysis::diagnostics::unknown_task_io;
use wdl_analysis::diagnostics::unsupported_function;
use wdl_analysis::document::Task;
use wdl_analysis::document::v1::infer_type_from_literal;
use wdl_analysis::stdlib::FunctionBindError;
use wdl_analysis::stdlib::MAX_PARAMETERS;
use wdl_analysis::types::ArrayType;
use wdl_analysis::types::Coercible as _;
use wdl_analysis::types::CompoundType;
use wdl_analysis::types::CustomType;
use wdl_analysis::types::HiddenType;
use wdl_analysis::types::MapType;
use wdl_analysis::types::Optional;
use wdl_analysis::types::PairType;
use wdl_analysis::types::PrimitiveType;
use wdl_analysis::types::StructType;
use wdl_analysis::types::Type;
use wdl_analysis::types::v1::ComparisonOperator;
use wdl_analysis::types::v1::ExprTypeEvaluator;
use wdl_analysis::types::v1::NumericOperator;
use wdl_analysis::types::v1::task_hint_types;
use wdl_ast::AstNode;
use wdl_ast::AstToken;
use wdl_ast::Diagnostic;
use wdl_ast::Ident;
use wdl_ast::Span;
use wdl_ast::SupportedVersion;
use wdl_ast::TreeNode;
use wdl_ast::v1::AccessExpr;
use wdl_ast::v1::CallExpr;
use wdl_ast::v1::Expr;
use wdl_ast::v1::IfExpr;
use wdl_ast::v1::IndexExpr;
use wdl_ast::v1::LiteralArray;
use wdl_ast::v1::LiteralExpr;
use wdl_ast::v1::LiteralHints;
use wdl_ast::v1::LiteralInput;
use wdl_ast::v1::LiteralMap;
use wdl_ast::v1::LiteralObject;
use wdl_ast::v1::LiteralOutput;
use wdl_ast::v1::LiteralPair;
use wdl_ast::v1::LiteralString;
use wdl_ast::v1::LiteralStringKind;
use wdl_ast::v1::LiteralStruct;
use wdl_ast::v1::LogicalAndExpr;
use wdl_ast::v1::LogicalNotExpr;
use wdl_ast::v1::LogicalOrExpr;
use wdl_ast::v1::NegationExpr;
use wdl_ast::v1::Placeholder;
use wdl_ast::v1::PlaceholderOption;
use wdl_ast::v1::StringPart;
use wdl_ast::v1::StrippedStringPart;
use wdl_ast::v1::UnwrapExpr;
use wdl_ast::version::V1;
use wdl_grammar::SyntaxKind;

use crate::Array;
use crate::Coercible;
use crate::CompoundValue;
use crate::EnumChoice;
use crate::EvaluationContext;
use crate::HiddenValue;
use crate::HintsValue;
use crate::InputValue;
use crate::Map;
use crate::Object;
use crate::OutputValue;
use crate::Pair;
use crate::PrimitiveValue;
use crate::Struct;
use crate::Value;
use crate::diagnostics::array_index_out_of_range;
use crate::diagnostics::division_by_zero;
use crate::diagnostics::exponent_not_in_range;
use crate::diagnostics::exponentiation_requirement;
use crate::diagnostics::float_not_in_range;
use crate::diagnostics::integer_negation_not_in_range;
use crate::diagnostics::integer_not_in_range;
use crate::diagnostics::map_key_not_found;
use crate::diagnostics::multiline_string_requirement;
use crate::diagnostics::not_an_object_member;
use crate::diagnostics::numeric_overflow;
use crate::diagnostics::runtime_argument_type_mismatch;
use crate::diagnostics::runtime_type_mismatch;
use crate::diagnostics::unwrap_requirement;
use crate::diagnostics::unwrapped_none;
use crate::stdlib::CallArgument;
use crate::stdlib::CallContext;
use crate::stdlib::STDLIB;
use crate::tree::SyntaxNode;
use crate::tree::SyntaxToken;

/// Represents a WDL V1 expression evaluator.
#[derive(Debug)]
pub(crate) struct ExprEvaluator<C> {
    /// The expression evaluation context.
    context: C,
    /// The nested count of placeholder evaluation.
    ///
    /// This is incremented immediately before a placeholder expression is
    /// evaluated and decremented immediately after.
    ///
    /// If the count is non-zero, special evaluation behavior is enabled for
    /// string interpolation.
    placeholders: usize,
    /// Tracks whether or not an expression evaluated to `None` instead of
    /// erroring because of a `None` operand during a placeholder evaluation.
    none_would_cause_error: bool,
}

impl<C: EvaluationContext> ExprEvaluator<C> {
    /// Creates a new expression evaluator.
    pub fn new(context: C) -> Self {
        Self {
            context,
            placeholders: 0,
            none_would_cause_error: false,
        }
    }

    /// Gets the context associated with the evaluator.
    pub fn context(&self) -> &C {
        &self.context
    }

    /// Evaluates the given expression.
    pub fn evaluate_expr<'a>(
        &'a mut self,
        expr: &'a Expr<SyntaxNode>,
    ) -> BoxFuture<'a, Result<Value, Diagnostic>> {
        async move {
            let value = match expr {
                Expr::Literal(expr) => self.evaluate_literal_expr(expr).await,
                Expr::NameRef(r) => {
                    let name = r.name();
                    self.context.resolve_name(name.text(), name.span())
                }
                Expr::Parenthesized(expr) => self.evaluate_expr(&expr.expr()).await,
                Expr::If(expr) => self.evaluate_if_expr(expr).await,
                Expr::LogicalNot(expr) => self.evaluate_logical_not_expr(expr).await,
                Expr::Negation(expr) => self.evaluate_negation_expr(expr).await,
                Expr::LogicalOr(expr) => self.evaluate_logical_or_expr(expr).await,
                Expr::LogicalAnd(expr) => self.evaluate_logical_and_expr(expr).await,
                Expr::Equality(expr) => {
                    let (lhs, rhs) = expr.operands();
                    self.evaluate_comparison_expr(
                        ComparisonOperator::Equality,
                        &lhs,
                        &rhs,
                        expr.span(),
                    )
                    .await
                }
                Expr::Inequality(expr) => {
                    let (lhs, rhs) = expr.operands();
                    self.evaluate_comparison_expr(
                        ComparisonOperator::Inequality,
                        &lhs,
                        &rhs,
                        expr.span(),
                    )
                    .await
                }
                Expr::Less(expr) => {
                    let (lhs, rhs) = expr.operands();
                    self.evaluate_comparison_expr(ComparisonOperator::Less, &lhs, &rhs, expr.span())
                        .await
                }
                Expr::LessEqual(expr) => {
                    let (lhs, rhs) = expr.operands();
                    self.evaluate_comparison_expr(
                        ComparisonOperator::LessEqual,
                        &lhs,
                        &rhs,
                        expr.span(),
                    )
                    .await
                }
                Expr::Greater(expr) => {
                    let (lhs, rhs) = expr.operands();
                    self.evaluate_comparison_expr(
                        ComparisonOperator::Greater,
                        &lhs,
                        &rhs,
                        expr.span(),
                    )
                    .await
                }
                Expr::GreaterEqual(expr) => {
                    let (lhs, rhs) = expr.operands();
                    self.evaluate_comparison_expr(
                        ComparisonOperator::GreaterEqual,
                        &lhs,
                        &rhs,
                        expr.span(),
                    )
                    .await
                }
                Expr::Addition(expr) => {
                    let (lhs, rhs) = expr.operands();
                    self.evaluate_numeric_expr(NumericOperator::Addition, &lhs, &rhs, expr.span())
                        .await
                }
                Expr::Subtraction(expr) => {
                    let (lhs, rhs) = expr.operands();
                    self.evaluate_numeric_expr(
                        NumericOperator::Subtraction,
                        &lhs,
                        &rhs,
                        expr.span(),
                    )
                    .await
                }
                Expr::Multiplication(expr) => {
                    let (lhs, rhs) = expr.operands();
                    self.evaluate_numeric_expr(
                        NumericOperator::Multiplication,
                        &lhs,
                        &rhs,
                        expr.span(),
                    )
                    .await
                }
                Expr::Division(expr) => {
                    let (lhs, rhs) = expr.operands();
                    self.evaluate_numeric_expr(NumericOperator::Division, &lhs, &rhs, expr.span())
                        .await
                }
                Expr::Modulo(expr) => {
                    let (lhs, rhs) = expr.operands();
                    self.evaluate_numeric_expr(NumericOperator::Modulo, &lhs, &rhs, expr.span())
                        .await
                }
                Expr::Exponentiation(expr) => {
                    if self.context.version() < SupportedVersion::V1(V1::Two) {
                        return Err(exponentiation_requirement(expr.span()));
                    }
                    let (lhs, rhs) = expr.operands();
                    self.evaluate_numeric_expr(
                        NumericOperator::Exponentiation,
                        &lhs,
                        &rhs,
                        expr.span(),
                    )
                    .await
                }
                Expr::Call(expr) => self.evaluate_call_expr(expr).await,
                Expr::Index(expr) => self.evaluate_index_expr(expr).await,
                Expr::Access(expr) => self.evaluate_access_expr(expr).await,
                Expr::Unwrap(expr) => {
                    if self.context.version() < SupportedVersion::V1(V1::Four) {
                        return Err(unwrap_requirement(expr.span()));
                    }
                    self.evaluate_unwrap_expr(expr).await
                }
            }?;

            Ok(value)
        }
        .boxed()
    }

    /// Evaluates a literal expression.
    async fn evaluate_literal_expr(
        &mut self,
        expr: &LiteralExpr<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        match expr {
            LiteralExpr::Boolean(lit) => Ok(lit.value().into()),
            LiteralExpr::Integer(lit) => Ok(lit
                .value()
                .ok_or_else(|| integer_not_in_range(lit.span()))?
                .into()),
            LiteralExpr::Float(lit) => Ok(lit
                .value()
                .ok_or_else(|| float_not_in_range(lit.span()))?
                .into()),
            LiteralExpr::String(lit) => self.evaluate_literal_string(lit).await,
            LiteralExpr::Array(lit) => self.evaluate_literal_array(lit).await,
            LiteralExpr::Pair(lit) => self.evaluate_literal_pair(lit).await,
            LiteralExpr::Map(lit) => self.evaluate_literal_map(lit).await,
            LiteralExpr::Object(lit) => self.evaluate_literal_object(lit).await,
            LiteralExpr::Struct(lit) => self.evaluate_literal_struct(lit).await,
            LiteralExpr::None(_) => Ok(Value::new_none(Type::None)),
            LiteralExpr::Hints(lit) => self.evaluate_literal_hints(lit).await,
            LiteralExpr::Input(lit) => self.evaluate_literal_input(lit).await,
            LiteralExpr::Output(lit) => self.evaluate_literal_output(lit).await,
        }
    }

    /// Evaluates a placeholder into the given string buffer.
    pub fn evaluate_placeholder<'a>(
        &'a mut self,
        placeholder: &'a Placeholder<SyntaxNode>,
        buffer: &'a mut String,
    ) -> BoxFuture<'a, Result<(), Diagnostic>> {
        /// The actual implementation for evaluating placeholders
        async fn imp<C: EvaluationContext>(
            evaluator: &mut ExprEvaluator<C>,
            placeholder: &Placeholder<SyntaxNode>,
            buffer: &mut String,
        ) -> Result<(), Diagnostic> {
            let expr = placeholder.expr();
            let value = evaluator.evaluate_expr(&expr).await?;

            // Validate the placeholder option
            if let Some(option) = placeholder.option() {
                let ty = value.ty();
                let valid = match option {
                    PlaceholderOption::Sep(_) => {
                        ty == Type::None
                            || ty.as_array().is_some_and(|array_ty| {
                                matches!(array_ty.element_type(), Type::Primitive(_, false))
                            })
                    }
                    PlaceholderOption::Default(_) => {
                        matches!(ty, Type::Primitive(..) | Type::None)
                    }
                    PlaceholderOption::TrueFalse(_) => {
                        matches!(ty, Type::Primitive(PrimitiveType::Boolean, _) | Type::None)
                    }
                };

                if !valid {
                    return Err(invalid_placeholder_option(&ty, expr.span(), &option));
                }
            }

            match value {
                Value::None(_) => {
                    if let Some(o) = placeholder.option().as_ref().and_then(|o| o.as_default()) {
                        buffer.push_str(
                            &evaluator
                                .evaluate_literal_string(&o.value())
                                .await?
                                .unwrap_string(),
                        )
                    }
                }
                Value::Primitive(PrimitiveValue::Boolean(v)) => {
                    match placeholder
                        .option()
                        .as_ref()
                        .and_then(|o| o.as_true_false())
                    {
                        Some(o) => {
                            let (t, f) = o.values();
                            if v {
                                buffer.push_str(
                                    &evaluator.evaluate_literal_string(&t).await?.unwrap_string(),
                                );
                            } else {
                                buffer.push_str(
                                    &evaluator.evaluate_literal_string(&f).await?.unwrap_string(),
                                );
                            }
                        }
                        None => write!(buffer, "{v}").unwrap(),
                    }
                }
                Value::Primitive(v) => {
                    write!(buffer, "{v}", v = v.raw(Some(&evaluator.context))).unwrap()
                }
                Value::Compound(CompoundValue::Array(v))
                    if matches!(placeholder.option(), Some(PlaceholderOption::Sep(_)))
                        && v.as_slice()
                            .iter()
                            .all(|e| matches!(e, Value::Primitive(_))) =>
                {
                    let option = placeholder.option().unwrap().unwrap_sep();

                    let sep = evaluator
                        .evaluate_literal_string(&option.separator())
                        .await?
                        .unwrap_string();
                    for (i, e) in v.as_slice().iter().enumerate() {
                        if i > 0 {
                            buffer.push_str(&sep);
                        }

                        match e {
                            Value::Primitive(v) => {
                                write!(buffer, "{v}", v = v.raw(Some(&evaluator.context))).unwrap()
                            }
                            _ => {
                                return Err(cannot_coerce_to_string(&v.ty(), expr.span()));
                            }
                        }
                    }
                }
                Value::Compound(CompoundValue::EnumChoice(e)) => {
                    write!(buffer, "{}", e.name()).unwrap()
                }
                v => {
                    return Err(cannot_coerce_to_string(&v.ty(), expr.span()));
                }
            }

            Ok(())
        }

        async {
            // Keep track of the start in case the placeholder evaluates to the
            // empty string because of a `None` value
            let start = buffer.len();

            // Bump the placeholder count while evaluating the placeholder
            self.placeholders += 1;
            let none_would_cause_error = std::mem::take(&mut self.none_would_cause_error);
            let result = imp(self, placeholder, buffer).await;
            self.placeholders -= 1;

            // If a `None` would have caused an error, truncate to the start of
            // the placeholder evaluation
            let result = match result {
                Ok(()) if self.none_would_cause_error => {
                    buffer.truncate(start);
                    Ok(())
                }
                result => result,
            };

            // Each placeholder is evaluated with its own flag; restore the
            // flag of the enclosing placeholder
            self.none_would_cause_error = none_would_cause_error;
            result
        }
        .boxed()
    }

    /// Evaluates a literal string expression.
    async fn evaluate_literal_string(
        &mut self,
        expr: &LiteralString<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        if expr.kind() == LiteralStringKind::Multiline
            && self.context.version() < SupportedVersion::V1(V1::Two)
        {
            return Err(multiline_string_requirement(expr.span()));
        }

        let mut s = String::new();
        match expr.strip_whitespace() {
            Some(parts) => {
                for part in parts {
                    match part {
                        StrippedStringPart::Text(t) => {
                            s.push_str(&t);
                        }
                        StrippedStringPart::Placeholder(placeholder) => {
                            self.evaluate_placeholder(&placeholder, &mut s).await?;
                        }
                    }
                }
            }
            _ => {
                for part in expr.parts() {
                    match part {
                        StringPart::Text(t) => {
                            t.unescape_to(&mut s);
                        }
                        StringPart::Placeholder(placeholder) => {
                            self.evaluate_placeholder(&placeholder, &mut s).await?;
                        }
                    }
                }
            }
        }

        Ok(PrimitiveValue::new_string(s).into())
    }

    /// Evaluates a literal array expression.
    async fn evaluate_literal_array(
        &mut self,
        expr: &LiteralArray<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        // Look at the first array element to determine the element type
        // The remaining elements must have a common type
        let mut elements = expr.elements();
        let (element_ty, values) = match elements.next() {
            Some(expr) => {
                let mut values = Vec::new();
                let mut spans = Vec::new();
                let value = self.evaluate_expr(&expr).await?;
                let mut expected = value.ty();
                let mut expected_span = expr.span();
                values.push(value);
                spans.push(expr.span());

                // Ensure the remaining element types share a common type
                for expr in elements {
                    let mut value = self.evaluate_expr(&expr).await?;
                    let actual = value.ty();

                    match expected.common_type(&actual) {
                        Some(ty) => {
                            value = value.coerce(Some(&self.context), &ty).map_err(|e| {
                                runtime_type_mismatch(e, &ty, expected_span, &actual, expr.span())
                            })?;
                            expected = ty;
                            expected_span = expr.span();
                        }
                        _ => {
                            return Err(no_common_type(
                                &expected,
                                expected_span,
                                &actual,
                                expr.span(),
                            ));
                        }
                    }

                    values.push(value);
                    spans.push(expr.span());
                }

                // Coerce all elements to the common type in place, as earlier
                // elements may not have been coerced to it (e.g. `["1", "2",
                // 3]`)
                for (value, span) in values.iter_mut().zip(spans) {
                    let actual = value.ty();
                    if !actual.eq(&expected) {
                        *value = value.coerce(Some(&self.context), &expected).map_err(|e| {
                            runtime_type_mismatch(e, &expected, expected_span, &actual, span)
                        })?;
                    }
                }

                (expected, values)
            }
            None => (Type::Union, Vec::new()),
        };

        Ok(
            Array::new_with_context(Some(&self.context), ArrayType::new(element_ty), values)
                .expect("array elements should coerce")
                .into(),
        )
    }

    /// Evaluates a literal pair expression.
    async fn evaluate_literal_pair(
        &mut self,
        expr: &LiteralPair<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let (left, right) = expr.exprs();
        let left = self.evaluate_expr(&left).await?;
        let right = self.evaluate_expr(&right).await?;
        Ok(Pair::new_with_context(
            Some(&self.context),
            PairType::new(left.ty(), right.ty()),
            left,
            right,
        )
        .expect("types should coerce")
        .into())
    }

    /// Evaluates a literal map expression.
    async fn evaluate_literal_map(
        &mut self,
        expr: &LiteralMap<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let mut items = expr.items();
        let (key_ty, value_ty, elements) = match items.next() {
            Some(item) => {
                let mut elements = Vec::new();

                // Evaluate the first key-value pair
                let (key, value) = item.key_value();
                let expected_key = self.evaluate_expr(&key).await?;
                let mut expected_key_ty = expected_key.ty();
                let mut expected_key_span = key.span();
                let expected_value = self.evaluate_expr(&value).await?;
                let mut expected_value_ty = expected_value.ty();
                let mut expected_value_span = value.span();

                // The key type must be primitive
                let key = match expected_key {
                    Value::Primitive(key) => key,
                    _ => {
                        return Err(map_key_not_primitive(key.span(), &expected_key.ty()));
                    }
                };

                let mut spans = vec![(expected_key_span, expected_value_span)];
                elements.push((key, expected_value));

                // Ensure the remaining items types share common types
                for item in items {
                    let (key, value) = item.key_value();
                    let mut actual_key = self.evaluate_expr(&key).await?;
                    let actual_key_ty = actual_key.ty();
                    let mut actual_value = self.evaluate_expr(&value).await?;
                    let actual_value_ty = actual_value.ty();

                    match expected_key_ty.common_type(&actual_key_ty) {
                        Some(ty) => {
                            actual_key =
                                actual_key.coerce(Some(&self.context), &ty).map_err(|e| {
                                    runtime_type_mismatch(
                                        e,
                                        &ty,
                                        expected_key_span,
                                        &actual_key_ty,
                                        key.span(),
                                    )
                                })?;
                            expected_key_ty = ty;
                            expected_key_span = key.span();
                        }
                        _ => {
                            // No common key type
                            return Err(no_common_type(
                                &expected_key_ty,
                                expected_key_span,
                                &actual_key_ty,
                                key.span(),
                            ));
                        }
                    }

                    match expected_value_ty.common_type(&actual_value_ty) {
                        Some(ty) => {
                            actual_value =
                                actual_value.coerce(Some(&self.context), &ty).map_err(|e| {
                                    runtime_type_mismatch(
                                        e,
                                        &ty,
                                        expected_value_span,
                                        &actual_value_ty,
                                        value.span(),
                                    )
                                })?;
                            expected_value_ty = ty;
                            expected_value_span = value.span();
                        }
                        _ => {
                            // No common value type
                            return Err(no_common_type(
                                &expected_value_ty,
                                expected_value_span,
                                &actual_value_ty,
                                value.span(),
                            ));
                        }
                    }

                    let actual_key = match actual_key {
                        Value::Primitive(key) => key,
                        _ => panic!("key {actual_key} is not primitive, but had a common type"),
                    };

                    elements.push((actual_key, actual_value));
                    spans.push((key.span(), value.span()));
                }

                // Coerce all keys and values to the common types in place, as
                // earlier items may not have been coerced to them (e.g.
                // `{"a": "1", "b": 2}`)
                for ((key, value), (key_span, value_span)) in elements.iter_mut().zip(spans) {
                    let actual_key_ty = key.ty();
                    if !actual_key_ty.eq(&expected_key_ty) {
                        *key = key
                            .coerce(Some(&self.context), &expected_key_ty)
                            .map_err(|e| {
                                runtime_type_mismatch(
                                    e,
                                    &expected_key_ty,
                                    expected_key_span,
                                    &actual_key_ty,
                                    key_span,
                                )
                            })?;
                    }

                    let actual_value_ty = value.ty();
                    if !actual_value_ty.eq(&expected_value_ty) {
                        *value = value
                            .coerce(Some(&self.context), &expected_value_ty)
                            .map_err(|e| {
                                runtime_type_mismatch(
                                    e,
                                    &expected_value_ty,
                                    expected_value_span,
                                    &actual_value_ty,
                                    value_span,
                                )
                            })?;
                    }
                }

                (expected_key_ty, expected_value_ty, elements)
            }
            None => (Type::Union, Type::Union, Vec::new()),
        };

        Ok(Map::new_with_context(
            Some(&self.context),
            MapType::new(key_ty, value_ty),
            elements,
        )
        .expect("map elements should coerce")
        .into())
    }

    /// Evaluates a literal object expression.
    async fn evaluate_literal_object(
        &mut self,
        expr: &LiteralObject<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let mut members = IndexMap::new();
        for item in expr.items() {
            let (name, expr) = item.name_value();
            let value = self.evaluate_expr(&expr).await?;
            members.insert(name.text().to_string(), value);
        }

        Ok(Object::new(members).into())
    }

    /// Evaluates a literal struct expression.
    async fn evaluate_literal_struct(
        &mut self,
        expr: &LiteralStruct<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let name = expr.name();
        let ty = self.context.resolve_type_name(name.text(), name.span())?;
        let struct_ty = ty.as_struct().expect("should be a struct type");

        // Evaluate the members
        let mut members = IndexMap::with_capacity(struct_ty.members().len());
        for item in expr.items() {
            let (n, v) = item.name_value();
            match struct_ty.members().get(n.text()) {
                Some(expected) => {
                    let value = self.evaluate_expr(&v).await?;
                    let value = value.coerce(Some(&self.context), expected).map_err(|e| {
                        runtime_type_mismatch(e, expected, n.span(), &value.ty(), v.span())
                    })?;

                    members.insert(n.text().to_string(), value);
                }
                _ => {
                    // Not a struct member
                    return Err(not_a_struct_member(name.text(), &n));
                }
            }
        }

        let mut iter = struct_ty.members().iter();
        while let Some((n, ty)) = iter.next() {
            // Check for optional members that should be set to `None`
            if ty.is_optional() {
                if !members.contains_key(n) {
                    members.insert(n.clone(), Value::new_none(ty.clone()));
                }
            } else {
                // Check for a missing required member
                if !members.contains_key(n) {
                    let mut missing = once(n)
                        .chain(iter.filter_map(|(n, ty)| {
                            if ty.is_optional() && !members.contains_key(n.as_str()) {
                                Some(n)
                            } else {
                                None
                            }
                        }))
                        .peekable();
                    let mut names: String = String::new();
                    let mut count = 0;
                    while let Some(n) = missing.next() {
                        match (missing.peek().is_none(), count) {
                            (true, c) if c > 1 => names.push_str(", and "),
                            (true, 1) => names.push_str(" and "),
                            (false, c) if c > 0 => names.push_str(", "),
                            _ => {}
                        }

                        write!(&mut names, "`{n}`").ok();
                        count += 1;
                    }

                    return Err(missing_struct_members(&name, count, &names));
                }
            }
        }

        let name = struct_ty.name().clone();
        Ok(Struct::new_unchecked(ty, name, members).into())
    }

    /// Evaluates a literal hints expression.
    async fn evaluate_literal_hints(
        &mut self,
        expr: &LiteralHints<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let mut members = IndexMap::new();
        for item in expr.items() {
            let name = item.name();
            let value = self.evaluate_hints_item(&name, &item.expr()).await?;
            members.insert(name.text().to_string(), value);
        }

        Ok(HintsValue::new(members).into())
    }

    /// Evaluates a hints item, whether in task `hints` section or a `hints`
    /// literal expression.
    pub(crate) async fn evaluate_hints_item(
        &mut self,
        name: &Ident<SyntaxToken>,
        expr: &Expr<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let value = self.evaluate_expr(expr).await?;
        if let Some(expected) = task_hint_types(self.context.version(), name.text(), true) {
            match expected
                .iter()
                .find_map(|ty| value.coerce(Some(&self.context), ty).ok())
            {
                Some(value) => {
                    return Ok(value);
                }
                _ => {
                    return Err(multiple_type_mismatch(
                        expected,
                        name.span(),
                        &value.ty(),
                        expr.span(),
                    ));
                }
            }
        }

        Ok(value)
    }

    /// Evaluates a literal input expression.
    async fn evaluate_literal_input(
        &mut self,
        expr: &LiteralInput<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let mut members = IndexMap::new();
        for item in expr.items() {
            let (name, value) = self
                .evaluate_literal_io_item(item.names(), item.expr(), Io::Input)
                .await?;
            members.insert(name, value);
        }

        Ok(InputValue::new(members).into())
    }

    /// Evaluates a literal output expression.
    async fn evaluate_literal_output(
        &mut self,
        expr: &LiteralOutput<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let mut members = IndexMap::new();
        for item in expr.items() {
            let (name, value) = self
                .evaluate_literal_io_item(item.names(), item.expr(), Io::Output)
                .await?;
            members.insert(name, value);
        }

        Ok(OutputValue::new(members).into())
    }

    /// Evaluates a literal input/output item.
    async fn evaluate_literal_io_item(
        &mut self,
        segments: impl Iterator<Item = Ident<SyntaxToken>>,
        expr: Expr<SyntaxNode>,
        io: Io,
    ) -> Result<(String, Value), Diagnostic> {
        let mut segments = segments.enumerate().peekable();

        let mut name = String::new();
        let value = self.evaluate_expr(&expr).await?;

        // The first name should be an input/output and then the remainder
        // should be a struct member
        let mut span = None;
        let mut struct_ty: Option<&StructType> = None;
        while let Some((i, segment)) = segments.next() {
            if !name.is_empty() {
                name.push('.');
            }

            name.push_str(segment.text());

            // The first name is an input or an output
            let ty = if i == 0 {
                span = Some(segment.span());

                match if io == Io::Input {
                    self.context
                        .task()
                        .expect("should have task")
                        .inputs()
                        .get(segment.text())
                        .map(|i| i.ty())
                } else {
                    self.context
                        .task()
                        .expect("should have task")
                        .outputs()
                        .get(segment.text())
                        .map(|o| o.ty())
                } {
                    Some(ty) => ty,
                    None => {
                        return Err(unknown_task_io(
                            self.context.task().expect("should have task").name(),
                            &segment,
                            io,
                        ));
                    }
                }
            } else {
                // Every other name is a struct member
                let start = span.unwrap().start();
                span = Some(Span::new(start, segment.span().end() - start));
                let s = struct_ty.unwrap();
                match s.members().get(segment.text()) {
                    Some(ty) => ty,
                    None => {
                        return Err(not_a_struct_member(s.name(), &segment));
                    }
                }
            };

            match ty.as_struct() {
                Some(s) => {
                    struct_ty = Some(s);
                }
                None if segments.peek().is_some() => {
                    return Err(not_a_struct(&segment, i == 0));
                }
                None => {
                    // It's ok for the last one to not name a struct
                }
            }
        }

        // The type of every item should be `hints`
        if !matches!(value.ty(), Type::Hidden(HiddenType::Hints)) {
            return Err(type_mismatch(
                &Type::Hidden(HiddenType::Hints),
                span.expect("should have span"),
                &value.ty(),
                expr.span(),
            ));
        }

        Ok((name, value))
    }

    /// Evaluates an `if` expression.
    async fn evaluate_if_expr(&mut self, expr: &IfExpr<SyntaxNode>) -> Result<Value, Diagnostic> {
        /// Used to translate an expression evaluation context to an expression
        /// type evaluation context.
        struct TypeContext<'a, C: EvaluationContext> {
            /// The expression evaluation context.
            context: &'a C,
            /// The diagnostics from evaluating the type of an expression.
            diagnostics: Diagnostics,
        }

        impl<C: EvaluationContext> wdl_analysis::types::v1::EvaluationContext for TypeContext<'_, C> {
            fn version(&self) -> SupportedVersion {
                self.context.version()
            }

            fn resolve_name(&mut self, name: &str, span: Span) -> Option<Type> {
                // Prefer the declared type, as the type of a value doesn't
                // preserve optionality
                self.context
                    .declared_type(name, span)
                    .or_else(|| self.context.resolve_name(name, span).map(|v| v.ty()).ok())
            }

            fn resolve_type_name(&mut self, name: &str, span: Span) -> Result<Type, Diagnostic> {
                self.context.resolve_type_name(name, span)
            }

            fn task(&self) -> Option<&Task> {
                self.context.task()
            }

            fn diagnostics_config(&self) -> DiagnosticsConfig {
                DiagnosticsConfig::except_all()
            }

            fn add_diagnostic(&mut self, diagnostic: Diagnostic) {
                self.diagnostics.add(diagnostic);
            }

            fn exceptable_add_diagnostic<N: TreeNode + Exceptable>(
                &mut self,
                diagnostic: Diagnostic,
                element: &N,
                exceptable_nodes: &Option<&'static [SyntaxKind]>,
            ) {
                self.diagnostics
                    .exceptable_add(diagnostic, element, exceptable_nodes);
            }
        }

        let (cond_expr, true_expr, false_expr) = expr.exprs();

        // Evaluate the conditional expression and the true expression or the
        // false expression, depending on the result of the conditional
        // expression
        let cond = self.evaluate_expr(&cond_expr).await?;
        let cond = self
            .coerce_value(
                cond,
                &PrimitiveType::Boolean.into(),
                cond_expr.span(),
                if_conditional_mismatch,
            )?
            .unwrap_boolean();
        let (value, true_ty, false_ty) = if cond {
            // Evaluate the `true` expression and calculate the type of the
            // `false` expression
            let value = self.evaluate_expr(&true_expr).await?;
            let mut context = TypeContext {
                context: &self.context,
                diagnostics: Diagnostics::default(),
            };
            let false_ty = ExprTypeEvaluator::new(&mut context)
                .evaluate_expr(&false_expr)
                .unwrap_or(Type::Union);

            let mut diagnostics: Vec<Diagnostic> = context.diagnostics.into();
            if let Some(diagnostic) = diagnostics.pop() {
                return Err(diagnostic);
            }

            let true_ty = value.ty();
            (value, true_ty, false_ty)
        } else {
            // Evaluate the `false` expression and calculate the type of the
            // `true` expression
            let value = self.evaluate_expr(&false_expr).await?;
            let mut context = TypeContext {
                context: &self.context,
                diagnostics: Diagnostics::default(),
            };
            let true_ty = ExprTypeEvaluator::new(&mut context)
                .evaluate_expr(&true_expr)
                .unwrap_or(Type::Union);

            let mut diagnostics: Vec<Diagnostic> = context.diagnostics.into();
            if let Some(diagnostic) = diagnostics.pop() {
                return Err(diagnostic);
            }

            let false_ty = value.ty();
            (value, true_ty, false_ty)
        };

        // Determine the common type of the true and false expressions
        // The value must be coerced to that type
        let ty = true_ty.common_type(&false_ty).ok_or_else(|| {
            type_mismatch(&true_ty, true_expr.span(), &false_ty, false_expr.span())
        })?;

        let span = if cond {
            true_expr.span()
        } else {
            false_expr.span()
        };

        value
            .coerce(Some(&self.context), &ty)
            .map_err(|e| Diagnostic::error(format!("{e:#}")).with_highlight(span))
    }

    /// Evaluates a `logical not` expression.
    async fn evaluate_logical_not_expr(
        &mut self,
        expr: &LogicalNotExpr<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        // The operand should be a boolean
        let operand = expr.operand();
        let value = self.evaluate_expr(&operand).await?;
        if self.evaluates_to_none(&value) {
            return Ok(value);
        }

        let value = self
            .coerce_value(
                value,
                &PrimitiveType::Boolean.into(),
                operand.span(),
                logical_not_mismatch,
            )?
            .unwrap_boolean();
        Ok((!value).into())
    }

    /// Evaluates an unwrap expression.
    async fn evaluate_unwrap_expr(
        &mut self,
        expr: &UnwrapExpr<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let operand = expr.operand();
        let value = self.evaluate_expr(&operand).await?;
        if self.evaluates_to_none(&value) {
            return Ok(value);
        }

        if value.is_none() {
            return Err(unwrapped_none(operand.span()));
        }

        Ok(value)
    }

    /// Evaluates a negation expression.
    async fn evaluate_negation_expr(
        &mut self,
        expr: &NegationExpr<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let operand = expr.operand();

        // If the operand is a literal integer, use the `negate` method
        // This handles literal values that aren't in range for negation
        if let Expr::Literal(LiteralExpr::Integer(lit)) = &operand {
            let start = expr.span().start();
            let span = Span::new(start, lit.span().end() - start);
            return Ok(lit
                .negate()
                .ok_or_else(|| integer_not_in_range(span))?
                .into());
        }

        let value = self.evaluate_expr(&operand).await?;
        if self.evaluates_to_none(&value) {
            return Ok(value);
        }

        let ty = value.ty();

        // If the type is `Int`, treat it as `Int`
        if ty.eq(&PrimitiveType::Integer.into()) {
            let value = value.unwrap_integer();
            return Ok(value
                .checked_neg()
                .ok_or_else(|| integer_negation_not_in_range(value, operand.span()))?
                .into());
        }

        // Otherwise, coerce to `Float` if possible
        let value = self
            .coerce_value(
                value,
                &PrimitiveType::Float.into(),
                operand.span(),
                |ty, span| {
                    multiple_type_mismatch(
                        &[PrimitiveType::Integer.into(), PrimitiveType::Float.into()],
                        span,
                        ty,
                        span,
                    )
                },
            )?
            .unwrap_float();
        Ok((-value).into())
    }

    /// Evaluates a `logical or` expression.
    async fn evaluate_logical_or_expr(
        &mut self,
        expr: &LogicalOrExpr<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let (lhs, rhs) = expr.operands();

        // Evaluate the left-hand side first
        let left = self.evaluate_expr(&lhs).await?;
        if self.evaluates_to_none(&left) {
            return Ok(left);
        }

        if self
            .coerce_value(
                left,
                &PrimitiveType::Boolean.into(),
                lhs.span(),
                logical_or_mismatch,
            )?
            .unwrap_boolean()
        {
            // Short-circuit if the left-hand side is true
            return Ok(true.into());
        }

        // Otherwise, evaluate the right-hand side
        let right = self.evaluate_expr(&rhs).await?;
        if self.evaluates_to_none(&right) {
            return Ok(right);
        }

        self.coerce_value(
            right,
            &PrimitiveType::Boolean.into(),
            rhs.span(),
            logical_or_mismatch,
        )
    }

    /// Evaluates a `logical and` expression.
    async fn evaluate_logical_and_expr(
        &mut self,
        expr: &LogicalAndExpr<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let (lhs, rhs) = expr.operands();

        // Evaluate the left-hand side first
        let left = self.evaluate_expr(&lhs).await?;
        if self.evaluates_to_none(&left) {
            return Ok(left);
        }

        if !self
            .coerce_value(
                left,
                &PrimitiveType::Boolean.into(),
                lhs.span(),
                logical_and_mismatch,
            )?
            .unwrap_boolean()
        {
            // Short-circuit if the left-hand side is false
            return Ok(false.into());
        }

        // Otherwise, evaluate the right-hand side
        let right = self.evaluate_expr(&rhs).await?;
        if self.evaluates_to_none(&right) {
            return Ok(right);
        }

        self.coerce_value(
            right,
            &PrimitiveType::Boolean.into(),
            rhs.span(),
            logical_and_mismatch,
        )
    }

    /// Evaluates a comparison expression.
    async fn evaluate_comparison_expr(
        &mut self,
        op: ComparisonOperator,
        lhs: &Expr<SyntaxNode>,
        rhs: &Expr<SyntaxNode>,
        span: Span,
    ) -> Result<Value, Diagnostic> {
        let left = self.evaluate_expr(lhs).await?;
        let right = self.evaluate_expr(rhs).await?;

        if !matches!(
            op,
            ComparisonOperator::Equality | ComparisonOperator::Inequality
        ) && (self.evaluates_to_none(&left) || self.evaluates_to_none(&right))
        {
            return Ok(if left.is_none() { left } else { right });
        }

        let (left, right) = match (&left, &right) {
            (
                Value::Primitive(PrimitiveValue::String(_)),
                Value::Primitive(
                    PrimitiveValue::Boolean(_)
                    | PrimitiveValue::Integer(_)
                    | PrimitiveValue::Float(_),
                ),
            ) => {
                let target = right.ty();
                let coerced = left.coerce(Some(&self.context), &target).map_err(|e| {
                    runtime_type_mismatch(e, &target, rhs.span(), &left.ty(), lhs.span())
                })?;
                (coerced, right)
            }
            (
                Value::Primitive(
                    PrimitiveValue::Boolean(_)
                    | PrimitiveValue::Integer(_)
                    | PrimitiveValue::Float(_),
                ),
                Value::Primitive(PrimitiveValue::String(_)),
            ) => {
                let target = left.ty();
                let coerced = right.coerce(Some(&self.context), &target).map_err(|e| {
                    runtime_type_mismatch(e, &target, lhs.span(), &right.ty(), rhs.span())
                })?;
                (left, coerced)
            }
            _ => (left, right),
        };

        match op {
            ComparisonOperator::Equality => Value::equals(&left, &right),
            ComparisonOperator::Inequality => Value::equals(&left, &right).map(|r| !r),
            ComparisonOperator::Less
            | ComparisonOperator::LessEqual
            | ComparisonOperator::Greater
            | ComparisonOperator::GreaterEqual => {
                // Only primitive types support other comparisons
                match (&left, &right) {
                    (Value::Primitive(left), Value::Primitive(right)) => {
                        PrimitiveValue::compare(left, right).map(|o| match o {
                            Ordering::Less => matches!(
                                op,
                                ComparisonOperator::Less | ComparisonOperator::LessEqual
                            ),
                            Ordering::Equal => matches!(
                                op,
                                ComparisonOperator::LessEqual | ComparisonOperator::GreaterEqual
                            ),
                            Ordering::Greater => matches!(
                                op,
                                ComparisonOperator::Greater | ComparisonOperator::GreaterEqual
                            ),
                        })
                    }
                    _ => None,
                }
            }
        }
        .map(Into::into)
        .ok_or_else(|| {
            comparison_mismatch(op, span, &left.ty(), lhs.span(), &right.ty(), rhs.span())
        })
    }

    /// Evaluates a numeric expression.
    async fn evaluate_numeric_expr(
        &mut self,
        op: NumericOperator,
        lhs: &Expr<SyntaxNode>,
        rhs: &Expr<SyntaxNode>,
        span: Span,
    ) -> Result<Value, Diagnostic> {
        /// Implements numeric operations on integer operands.
        fn int_numeric_op(
            op: NumericOperator,
            left: i64,
            right: i64,
            span: Span,
            rhs_span: Span,
        ) -> Result<i64, Diagnostic> {
            match op {
                NumericOperator::Addition => left
                    .checked_add(right)
                    .ok_or_else(|| numeric_overflow(span)),
                NumericOperator::Subtraction => left
                    .checked_sub(right)
                    .ok_or_else(|| numeric_overflow(span)),
                NumericOperator::Multiplication => left
                    .checked_mul(right)
                    .ok_or_else(|| numeric_overflow(span)),
                NumericOperator::Division => {
                    if right == 0 {
                        return Err(division_by_zero(span, rhs_span));
                    }

                    left.checked_div(right)
                        .ok_or_else(|| numeric_overflow(span))
                }
                NumericOperator::Modulo => {
                    if right == 0 {
                        return Err(division_by_zero(span, rhs_span));
                    }

                    // The only overflowing case is `i64::MIN % -1`, whose exact
                    // result is zero; `wrapping_rem` returns that value instead
                    // of overflowing
                    Ok(left.wrapping_rem(right))
                }
                NumericOperator::Exponentiation => left
                    .checked_pow(
                        (right)
                            .try_into()
                            .map_err(|_| exponent_not_in_range(rhs_span))?,
                    )
                    .ok_or_else(|| numeric_overflow(span)),
            }
        }

        /// Implements numeric operations on floating point operands.
        fn float_numeric_op(
            op: NumericOperator,
            left: f64,
            right: f64,
            span: Span,
            rhs_span: Span,
        ) -> Result<f64, Diagnostic> {
            let result = match op {
                NumericOperator::Addition => left + right,
                NumericOperator::Subtraction => left - right,
                NumericOperator::Multiplication => left * right,
                NumericOperator::Division => {
                    // Also matches negative zero
                    if right == 0.0 {
                        return Err(division_by_zero(span, rhs_span));
                    }

                    left / right
                }
                NumericOperator::Modulo => {
                    // Also matches negative zero
                    if right == 0.0 {
                        return Err(division_by_zero(span, rhs_span));
                    }

                    // Rust's `%` truncates the quotient toward zero, as WDL
                    // requires
                    left % right
                }
                NumericOperator::Exponentiation => left.pow(right),
            };

            // If the operation resulted in NaN or +/- infinity, then treat it
            // like an numerical overflow; WDL has no way of representing these
            // values
            if result.is_nan() || result.is_infinite() {
                return Err(numeric_overflow(span));
            }

            Ok(result)
        }

        let left = self.evaluate_expr(lhs).await?;
        let right = self.evaluate_expr(rhs).await?;

        match (&left, &right) {
            (
                Value::Primitive(PrimitiveValue::Integer(left)),
                Value::Primitive(PrimitiveValue::Integer(right)),
            ) => return Ok(int_numeric_op(op, *left, *right, span, rhs.span())?.into()),
            (Value::Primitive(PrimitiveValue::String(left)), Value::Primitive(right))
                if op == NumericOperator::Addition
                    && !matches!(right, PrimitiveValue::Boolean(_)) =>
            {
                return Ok(PrimitiveValue::new_string(format!(
                    "{left}{right}",
                    right = right.raw(Some(&self.context))
                ))
                .into());
            }
            (Value::Primitive(left), Value::Primitive(PrimitiveValue::String(right)))
                if op == NumericOperator::Addition
                    && !matches!(left, PrimitiveValue::Boolean(_)) =>
            {
                return Ok(PrimitiveValue::new_string(format!(
                    "{left}{right}",
                    left = left.raw(Some(&self.context))
                ))
                .into());
            }
            (Value::Primitive(PrimitiveValue::String(_)), Value::None(_))
            | (Value::None(_), Value::Primitive(PrimitiveValue::String(_)))
                if op == NumericOperator::Addition && self.placeholders > 0 =>
            {
                // Allow string concatenation with `None` in placeholders, which
                // evaluates to `None`
                return Ok(Value::new_none(Type::None));
            }
            _ => {}
        }

        if self.placeholders > 0 && (left.is_none() || right.is_none()) {
            if matches!(op, NumericOperator::Division | NumericOperator::Modulo)
                && match &right {
                    Value::Primitive(PrimitiveValue::Integer(0)) => true,
                    // Also matches negative zero
                    Value::Primitive(PrimitiveValue::Float(v)) => *v == 0.0,
                    _ => false,
                }
            {
                return Err(division_by_zero(span, rhs.span()));
            }

            self.none_would_cause_error = true;
            return Ok(if left.is_none() { left } else { right });
        }

        let float_ty = Type::from(PrimitiveType::Float);
        let (left_ty, right_ty) = (left.ty(), right.ty());
        if left_ty.is_coercible_to(&float_ty) && right_ty.is_coercible_to(&float_ty) {
            let left = left
                .coerce(Some(&self.context), &float_ty)
                .map_err(|e| runtime_type_mismatch(e, &float_ty, rhs.span(), &left_ty, lhs.span()))?
                .unwrap_float();
            let right = right
                .coerce(Some(&self.context), &float_ty)
                .map_err(|e| {
                    runtime_type_mismatch(e, &float_ty, lhs.span(), &right_ty, rhs.span())
                })?
                .unwrap_float();
            return Ok(float_numeric_op(op, left, right, span, rhs.span())?.into());
        }

        Err(numeric_mismatch(
            op,
            span,
            &left_ty,
            lhs.span(),
            &right_ty,
            rhs.span(),
        ))
    }

    /// Evaluates a call expression.
    async fn evaluate_call_expr(
        &mut self,
        expr: &CallExpr<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let target = expr.target();
        match wdl_analysis::stdlib::STDLIB.function(target.text()) {
            Some(f) => {
                // Evaluate the argument expressions
                let mut count = 0;
                let mut types = [const { Type::Union }; MAX_PARAMETERS];
                let mut arguments: [CallArgument; MAX_PARAMETERS] =
                    std::array::repeat(CallArgument::none());
                for arg in expr.arguments() {
                    if count < MAX_PARAMETERS {
                        let v = self.evaluate_expr(&arg).await?;
                        types[count] = v.ty();
                        arguments[count] = CallArgument::new(v, arg.span());
                    }

                    count += 1;
                }

                // First bind the function based on the argument types, then
                // dispatch the call
                let types = &types[..count.min(MAX_PARAMETERS)];
                let arguments = &mut arguments[..count.min(MAX_PARAMETERS)];
                if count <= MAX_PARAMETERS {
                    match f.bind(self.context.version(), types) {
                        Ok(binding) => {
                            // `select_first` is currently the only WDL
                            // function that raises an error due to being
                            // passed `None` values, so it is treated as
                            // evaluating to `None` in placeholders
                            if self.placeholders > 0
                                && target.text() == "select_first"
                                && arguments.len() == 1
                                && arguments[0].value.as_array().is_some_and(|array| {
                                    !array.as_slice().is_empty()
                                        && array.as_slice().iter().all(Value::is_none)
                                })
                            {
                                self.none_would_cause_error = true;
                                return Ok(Value::new_none(Type::None));
                            }

                            // Coerce `String` arguments to `Int`, `Float`, or
                            // `Boolean` parameters up front so that an invalid
                            // value reports an error and implementations
                            // receive the coerced value
                            for (argument, ty) in arguments
                                .iter_mut()
                                .zip(binding.signature().realize_parameter_types(types))
                            {
                                let Some(ty) = ty else { continue };
                                if argument.value.as_string().is_none()
                                    || !matches!(
                                        ty.as_primitive(),
                                        Some(
                                            PrimitiveType::Integer
                                                | PrimitiveType::Float
                                                | PrimitiveType::Boolean
                                        )
                                    )
                                {
                                    continue;
                                }

                                let actual = argument.value.ty();
                                argument.value = argument
                                    .value
                                    .coerce(Some(&self.context), &ty)
                                    .map_err(|e| {
                                        runtime_argument_type_mismatch(
                                            e,
                                            target.text(),
                                            &ty,
                                            &actual,
                                            argument.span,
                                        )
                                    })?;
                            }

                            let context = CallContext::new(
                                &mut self.context,
                                target.span(),
                                arguments,
                                binding.return_type().clone(),
                            );

                            STDLIB
                                .get(target.text())
                                .expect("should have implementation")
                                .call(binding, context)
                                .await
                        }
                        Err(FunctionBindError::RequiresVersion(minimum)) => {
                            Err(unsupported_function(minimum, target.text(), target.span()))
                        }
                        Err(FunctionBindError::TooFewArguments(minimum)) => Err(too_few_arguments(
                            target.text(),
                            target.span(),
                            minimum,
                            arguments.len(),
                        )),
                        Err(FunctionBindError::TooManyArguments(maximum)) => {
                            Err(too_many_arguments(
                                target.text(),
                                target.span(),
                                maximum,
                                arguments.len(),
                                expr.arguments().skip(maximum).map(|e| e.span()),
                            ))
                        }
                        Err(FunctionBindError::ArgumentTypeMismatch { index, expected }) => {
                            Err(argument_type_mismatch(
                                target.text(),
                                &expected,
                                &types[index],
                                expr.arguments()
                                    .nth(index)
                                    .map(|e| e.span())
                                    .expect("should have span"),
                            ))
                        }
                        Err(FunctionBindError::Ambiguous { first, second }) => Err(
                            ambiguous_argument(target.text(), target.span(), &first, &second),
                        ),
                    }
                } else {
                    // Exceeded the maximum number of arguments to any function
                    match f.param_min_max(self.context.version()) {
                        Some((_, max)) => {
                            assert!(max <= MAX_PARAMETERS);
                            Err(too_many_arguments(
                                target.text(),
                                target.span(),
                                max,
                                count,
                                expr.arguments().skip(max).map(|e| e.span()),
                            ))
                        }
                        None => Err(unsupported_function(
                            f.minimum_version(),
                            target.text(),
                            target.span(),
                        )),
                    }
                }
            }
            None => Err(unknown_function(target.text(), target.span())),
        }
    }

    /// Evaluates the type of an index expression.
    async fn evaluate_index_expr(
        &mut self,
        expr: &IndexExpr<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let (target, index) = expr.operands();
        let target_value = self.evaluate_expr(&target).await?;
        if self.evaluates_to_none(&target_value) {
            self.evaluate_expr(&index).await?;
            return Ok(target_value);
        }

        match target_value {
            Value::Compound(CompoundValue::Array(array)) => {
                let index_ty = Type::from(PrimitiveType::Integer);
                let index_value = self.evaluate_expr(&index).await?;
                let i = self
                    .coerce_value(index_value, &index_ty, index.span(), |ty, span| {
                        index_type_mismatch(&index_ty, ty, span)
                    })?
                    .unwrap_integer();

                match i.try_into().map(|i: usize| array.as_slice().get(i)) {
                    Ok(Some(value)) => Ok(value.clone()),
                    _ => Err(array_index_out_of_range(
                        i,
                        array.len(),
                        index.span(),
                        target.span(),
                    )),
                }
            }
            Value::Compound(CompoundValue::Map(map)) => {
                let key_type = map
                    .ty()
                    .as_map()
                    .expect("should be a map type")
                    .key_type()
                    .as_primitive()
                    .ok_or_else(|| map_key_not_found(index.span()))?;

                let key_ty = Type::from(key_type);
                let key_value = self.evaluate_expr(&index).await?;
                let key =
                    match self.coerce_value(key_value, &key_ty, index.span(), |ty, span| {
                        index_type_mismatch(&key_ty, ty, span)
                    })? {
                        Value::Primitive(key) => key,
                        _ => unreachable!("coerced map key should be primitive"),
                    };

                match map.get(&key) {
                    Some(value) => Ok(value.clone()),
                    None => Err(map_key_not_found(index.span())),
                }
            }
            value => Err(cannot_index(&value.ty(), target.span())),
        }
    }

    /// Evaluates the type of an access expression.
    async fn evaluate_access_expr(
        &mut self,
        expr: &AccessExpr<SyntaxNode>,
    ) -> Result<Value, Diagnostic> {
        let (target, name) = expr.operands();
        let target_value = self.evaluate_expr(&target).await?;
        if self.evaluates_to_none(&target_value) {
            return Ok(target_value);
        }

        match target_value {
            Value::Compound(CompoundValue::Pair(pair)) => match name.text() {
                "left" => Ok(pair.left().clone()),
                "right" => Ok(pair.right().clone()),
                _ => Err(not_a_pair_accessor(&name)),
            },
            Value::Compound(CompoundValue::Struct(s)) => match s.get(name.text()) {
                Some(value) => Ok(value.clone()),
                None => Err(not_a_struct_member(
                    s.ty().as_struct().expect("should be a struct type").name(),
                    &name,
                )),
            },
            Value::Compound(CompoundValue::Object(object)) => self
                .context
                .object_access(&object, name.text())
                .or_else(|| object.get(name.text()).cloned())
                .ok_or_else(|| not_an_object_member(&name)),
            Value::Hidden(HiddenValue::TaskPreEvaluation(task)) => match task.field(name.text()) {
                Some(value) => Ok(value.clone()),
                None => Err(not_a_task_member(&name)),
            },
            Value::Hidden(HiddenValue::TaskPostEvaluation(task)) => {
                match task.field(self.context.version(), name.text()) {
                    Some(value) => Ok(value.clone()),
                    None => Err(not_a_task_member(&name)),
                }
            }
            Value::Hidden(HiddenValue::PreviousTaskData(prev)) => {
                match prev.field(self.context.version(), name.text()) {
                    Some(value) => Ok(value),
                    None => Err(not_a_previous_task_data_member(&name)),
                }
            }
            Value::Call(call) => match call.outputs().get(name.text()) {
                Some(value) => Ok(value.clone()),
                None => Err(unknown_call_io(call.ty(), &name, Io::Output)),
            },
            Value::TypeNameRef(v) => {
                if let Some(enum_ty) = v.as_enum() {
                    let value = self
                        .context()
                        .enum_choice_value(v.name(), name.text())
                        .map_err(|e| {
                            if enum_ty.choices().iter().any(|c| c == name.text()) {
                                e.with_highlight(name.span())
                            } else {
                                not_an_enum_choice(v.name(), &name)
                            }
                        })?;

                    let choice = EnumChoice::new(enum_ty.clone(), name.text(), value);
                    Ok(Value::Compound(CompoundValue::EnumChoice(choice)))
                } else {
                    Err(cannot_access(v.ty(), target.span()))
                }
            }
            value => Err(cannot_access(&value.ty(), target.span())),
        }
    }

    /// Treats a `None` operand as evaluating to `None` instead of erroring
    /// while evaluating a placeholder.
    fn evaluates_to_none(&mut self, operand: &Value) -> bool {
        if self.placeholders > 0 && operand.is_none() {
            self.none_would_cause_error = true;
            true
        } else {
            false
        }
    }

    /// Coerces a value to `target`, returning `mismatch` for incompatible types
    /// or a runtime type mismatch diagnostic if a runtime coercion fails.
    fn coerce_value(
        &self,
        value: Value,
        target: &Type,
        span: Span,
        mismatch: impl FnOnce(&Type, Span) -> Diagnostic,
    ) -> Result<Value, Diagnostic> {
        let actual = value.ty();
        if !actual.is_coercible_to(target) {
            return Err(mismatch(&actual, span));
        }

        value
            .coerce(Some(&self.context), target)
            .map_err(|e| runtime_type_mismatch(e, target, span, &actual, span))
    }
}

/// Checks that a provided type matches the literal expression type.
///
/// # Panics
///
/// Panics if the expression does not match the expected literal type.
macro_rules! match_literal_value {
    ($expr:expr, $variant:ident($binding:ident), $ty:expr) => {
        let Expr::Literal(LiteralExpr::$variant($binding)) = $expr else {
            panic!(
                "expected `LiteralExpr::{expr}` expression for `{ty}` type",
                expr = stringify!($variant),
                ty = stringify!($ty)
            );
        };
    };
}

/// Parses a constant value from an AST expression and target type.
///
/// Returns `None` if the value cannot be parsed as a constant value or if it
/// cannot be coerced to the target type (e.g. a `String` that does not contain
/// a valid `Int`).
///
/// # Panics
///
/// Panics if any of the expressions do not match their expected literal type.
/// This should be caught at analysis time.
pub(super) fn parse_constant_value(target_ty: &Type, expr: &Expr) -> Option<Value> {
    let value = match target_ty {
        Type::Primitive(..) => {
            let Expr::Literal(literal) = expr else {
                panic!("expected a literal expression for {target_ty:#}");
            };

            Some(Value::Primitive(match literal {
                LiteralExpr::Boolean(b) => PrimitiveValue::Boolean(b.value()),
                LiteralExpr::Integer(i) => PrimitiveValue::Integer(i.value()?),
                LiteralExpr::Float(f) => PrimitiveValue::Float(f.value()?.into()),
                LiteralExpr::String(s) => PrimitiveValue::new_string(s.text()?.text()),
                _ => panic!("expected a primitive literal expression for {target_ty:#}"),
            }))
        }
        Type::Compound(CompoundType::Array(array_ty), _) => {
            match_literal_value!(expr, Array(arr), CompoundType::Array);
            let element_type = array_ty.element_type();
            let elements: Option<Vec<Value>> = arr
                .elements()
                .map(|e| parse_constant_value(element_type, &e))
                .collect();
            Some(Value::Compound(CompoundValue::Array(
                Array::new(array_ty.clone(), elements?).expect("array construction should succeed"),
            )))
        }
        Type::Compound(CompoundType::Pair(pair_ty), _) => {
            match_literal_value!(expr, Pair(pair), CompoundType::Pair);
            let (left_expr, right_expr) = pair.exprs();
            let left = parse_constant_value(pair_ty.left_type(), &left_expr)?;
            let right = parse_constant_value(pair_ty.right_type(), &right_expr)?;
            Some(Value::Compound(CompoundValue::Pair(
                Pair::new(pair_ty.clone(), left, right).expect("pair construction should succeed"),
            )))
        }
        Type::Compound(CompoundType::Map(map_ty), _) => {
            match_literal_value!(expr, Map(map), CompoundType::Map);
            let key_type = map_ty.key_type();
            let value_type = map_ty.value_type();
            let entries: Option<Vec<(PrimitiveValue, Value)>> = map
                .items()
                .map(|item| {
                    let (key_expr, val_expr) = item.key_value();
                    let key = parse_constant_value(key_type, &key_expr)?
                        .as_primitive()
                        .cloned()
                        .expect("key should be primitive");
                    let val = parse_constant_value(value_type, &val_expr)?;
                    Some((key, val))
                })
                .collect();
            Some(Value::Compound(CompoundValue::Map(
                Map::new(map_ty.clone(), entries?).expect("map construction should succeed"),
            )))
        }
        Type::Compound(CompoundType::Custom(CustomType::Struct(struct_ty)), _) => {
            match_literal_value!(expr, Struct(s), CustomType::Struct);
            let members: Option<indexmap::IndexMap<String, Value>> = s
                .items()
                .map(|item| {
                    let (name, val_expr) = item.name_value();
                    let name_str = name.text().to_string();
                    let member_type = struct_ty
                        .members()
                        .get(&name_str)
                        .expect("member should exist in struct type");
                    let val = parse_constant_value(member_type, &val_expr)?;
                    Some((name_str, val))
                })
                .collect();
            Some(Value::Compound(CompoundValue::Object(Object::new(
                members?,
            ))))
        }
        Type::Object | Type::OptionalObject => {
            match_literal_value!(expr, Object(obj), ty);
            let members: Option<indexmap::IndexMap<String, Value>> = obj
                .items()
                .map(|item| {
                    let (name, val_expr) = item.name_value();
                    let name_str = name.text().to_string();

                    // Infer the type from the literal expression and
                    // recursively extract value
                    let inferred_ty = infer_type_from_literal(&val_expr)?;
                    let val = parse_constant_value(&inferred_ty, &val_expr)?;
                    Some((name_str, val))
                })
                .collect();
            Some(Value::Compound(CompoundValue::Object(Object::new(
                members?,
            ))))
        }
        _ => None,
    }?;

    value.coerce(None, target_ty).ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::Arc;

    use anyhow::Result;
    use cloud_copy::ContentDigest;
    use cloud_copy::TransferEvent;
    use pretty_assertions::assert_eq;
    use regex::Regex;
    use tempfile::TempDir;
    use tokio::sync::broadcast;
    use tokio_util::sync::CancellationToken;
    use url::Url;
    use wdl_analysis::diagnostics::unknown_name;
    use wdl_analysis::diagnostics::unknown_type;
    use wdl_analysis::types::StructType;
    use wdl_ast::NewRoot;
    use wdl_grammar::construct_tree;
    use wdl_grammar::grammar::v1;
    use wdl_grammar::lexer::Lexer;

    use super::*;
    use crate::Cache;
    use crate::Engine;
    use crate::EvaluationConfig;
    use crate::EvaluationHttpClient;
    use crate::EvaluationPath;
    use crate::Events;
    use crate::TypeNameRefValue;
    use crate::eval::Scope;
    use crate::eval::ScopeRef;
    use crate::http::HttpClient;
    use crate::http::Location;

    /// Represents a test environment.
    pub(crate) struct TestEnv {
        /// The scopes for the test.
        scopes: Vec<Scope>,
        /// The structs for the test.
        structs: HashMap<&'static str, Type>,
        /// The enums for the test.
        enums: HashMap<&'static str, Type>,
        /// The test directory.
        test_dir: TempDir,
        /// The evaluation base directory.
        base_dir: EvaluationPath,
        /// The current directory.
        temp_dir: TempDir,
    }

    impl TestEnv {
        fn scope(&self) -> ScopeRef<'_> {
            ScopeRef::new(&self.scopes, 0)
        }

        pub fn insert_name(&mut self, name: impl Into<String>, value: impl Into<Value>) {
            self.scopes[0].insert(name, value);
        }

        pub fn insert_struct(&mut self, name: &'static str, ty: impl Into<Type>) {
            self.structs.insert(name, ty.into());
        }

        pub fn insert_enum(&mut self, name: &'static str, ty: impl Into<Type>) {
            self.enums.insert(name, ty.into());
        }

        pub fn base_dir(&self) -> &EvaluationPath {
            &self.base_dir
        }

        pub fn temp_dir(&self) -> &Path {
            self.temp_dir.path()
        }

        pub fn write_file(&self, name: &str, bytes: impl AsRef<[u8]>) {
            fs::write(self.test_dir.path().join(name), bytes).expect("failed to create temp file");
        }
    }

    impl Default for TestEnv {
        fn default() -> Self {
            let test_dir = TempDir::new().expect("failed to create test directory");
            let base_dir = test_dir.path().into();

            Self {
                scopes: vec![Scope::default()],
                structs: Default::default(),
                enums: Default::default(),
                test_dir,
                base_dir,
                temp_dir: TempDir::new().expect("failed to create temp directory"),
            }
        }
    }

    /// A test HTTP client that supports URLs that use `example.com` as the host
    /// name.
    struct TestHttpClient(PathBuf);

    impl HttpClient for TestHttpClient {
        fn download<'a>(
            &'a self,
            source: &'a Url,
            _: Option<broadcast::Sender<TransferEvent>>,
            _: &'a CancellationToken,
            _: &'a Cache<Url, Location>,
        ) -> BoxFuture<'a, Result<Location>> {
            async {
                // For tests, redirect requests to example.com to files relative
                // to the work dir
                if source.authority() == "example.com" {
                    return Ok(Location::Path(
                        self.0
                            .join(source.path().strip_prefix('/').unwrap_or(source.path())),
                    ));
                }

                panic!("expected test to use example.com URL");
            }
            .boxed()
        }

        fn upload<'a>(
            &'a self,
            _: &'a Path,
            _: &'a Url,
            _: Option<broadcast::Sender<TransferEvent>>,
            _: &'a CancellationToken,
            _: &'a Cache<Url, ()>,
        ) -> BoxFuture<'a, Result<()>> {
            unimplemented!()
        }

        fn size<'a>(
            &'a self,
            _: &'a Url,
            _: &'a CancellationToken,
            _: &'a Cache<Url, Option<u64>>,
        ) -> BoxFuture<'a, anyhow::Result<Option<u64>>> {
            std::future::ready(Ok(Some(1234))).boxed()
        }

        fn walk<'a>(
            &'a self,
            url: &'a Url,
            _: &'a CancellationToken,
            _: &'a Cache<Url, Arc<[String]>>,
        ) -> BoxFuture<'a, Result<Arc<[String]>>> {
            async move {
                assert_eq!(url.authority(), "example.com");
                let root = self
                    .0
                    .join(url.path().strip_prefix('/').unwrap_or(url.path()));
                if !root.is_dir() {
                    return Ok(Vec::<String>::new().into());
                }

                let mut paths = Vec::new();
                for entry in walkdir::WalkDir::new(&root).min_depth(1) {
                    let entry = entry?;
                    if entry.file_type().is_file() {
                        paths.push(
                            entry
                                .path()
                                .strip_prefix(&root)?
                                .components()
                                .map(|c| c.as_os_str().to_str().expect("path should be UTF-8"))
                                .collect::<Vec<_>>()
                                .join("/"),
                        );
                    }
                }
                Ok(paths.into())
            }
            .boxed()
        }

        fn exists<'a>(
            &'a self,
            url: &'a Url,
            token: &'a CancellationToken,
            cache: &'a Cache<Url, bool>,
        ) -> BoxFuture<'a, Result<bool>> {
            async move {
                assert_eq!(url.authority(), "example.com");
                // Use the cache like the default client so tests observe
                // caching
                cache
                    .get_by_ref(url, token, async || {
                        if url.path().starts_with("/error") {
                            anyhow::bail!("failed to determine existence of `{url}`");
                        }

                        Ok(self
                            .0
                            .join(url.path().strip_prefix('/').unwrap_or(url.path()))
                            .exists())
                    })
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("operation was cancelled"))
            }
            .boxed()
        }

        fn digest<'a>(
            &'a self,
            _: &'a Url,
            _: &'a CancellationToken,
            _: &'a Cache<Url, Option<Arc<ContentDigest>>>,
        ) -> BoxFuture<'a, Result<Option<Arc<ContentDigest>>>> {
            unimplemented!()
        }
    }

    /// Represents test evaluation context to an expression evaluator.
    pub struct TestEvaluationContext<'a> {
        /// The test environment.
        env: &'a TestEnv,
        /// The evaluation HTTP client.
        client: EvaluationHttpClient,
        /// The cancellation token for HTTP operations.
        token: CancellationToken,
        /// The supported version of WDL being evaluated.
        version: SupportedVersion,
        /// The stdout value from a task's execution.
        stdout: Option<Value>,
        /// The stderr value from a task's execution.
        stderr: Option<Value>,
    }

    impl<'a> TestEvaluationContext<'a> {
        pub async fn new(env: &'a TestEnv, version: SupportedVersion) -> Self {
            let engine = Engine::new_with_http_client(
                EvaluationConfig::local(),
                TestHttpClient(env.test_dir.path().into()),
            )
            .await
            .unwrap();

            let client = EvaluationHttpClient::new(&engine, &Events::default());

            Self {
                env,
                client,
                token: Default::default(),
                version,
                stdout: None,
                stderr: None,
            }
        }

        /// Gets the HTTP client used by the evaluation context.
        pub fn http_client(&self) -> &EvaluationHttpClient {
            &self.client
        }

        /// Sets the stdout to use for the evaluation context.
        pub fn with_stdout(mut self, stdout: impl Into<Value>) -> Self {
            self.stdout = Some(stdout.into());
            self
        }

        /// Sets the stderr to use for the evaluation context.
        pub fn with_stderr(mut self, stderr: impl Into<Value>) -> Self {
            self.stderr = Some(stderr.into());
            self
        }
    }

    impl EvaluationContext for TestEvaluationContext<'_> {
        fn version(&self) -> SupportedVersion {
            self.version
        }

        fn resolve_name(&self, name: &str, span: Span) -> Result<Value, Diagnostic> {
            // Check if there are any variables with this name and return if so.
            if let Some(var) = self.env.scope().lookup(name).cloned() {
                return Ok(var);
            }

            // If the name is a reference to a struct, return it as a
            // [`Value::TypeNameRef`].
            if let Some(ty) = self.env.structs.get(name) {
                return Ok(TypeNameRefValue::new(
                    name,
                    ty.as_struct().expect("should be struct type").clone(),
                )
                .into());
            }

            // If the name is a reference to an enum, return it as a
            // [`Value::TypeNameRef`].
            if let Some(ty) = self.env.enums.get(name) {
                return Ok(TypeNameRefValue::new(
                    name,
                    ty.as_enum().expect("should be enum type").clone(),
                )
                .into());
            }

            Err(unknown_name(name, span))
        }

        fn resolve_type_name(&self, name: &str, span: Span) -> Result<Type, Diagnostic> {
            self.env
                .structs
                .get(name)
                .or_else(|| self.env.enums.get(name))
                .cloned()
                .ok_or_else(|| unknown_type(name, span))
        }

        fn enum_choice_value(
            &self,
            _enum_name: &str,
            _choice_name: &str,
        ) -> Result<Value, Diagnostic> {
            unimplemented!();
        }

        fn base_dir(&self) -> &EvaluationPath {
            self.env.base_dir()
        }

        fn temp_dir(&self) -> &Path {
            self.env.temp_dir()
        }

        fn stdout(&self) -> Option<&Value> {
            self.stdout.as_ref()
        }

        fn stderr(&self) -> Option<&Value> {
            self.stderr.as_ref()
        }

        fn http(&self) -> (&EvaluationHttpClient, &CancellationToken) {
            (&self.client, &self.token)
        }

        fn compile_regex(&self, pattern: &str) -> Result<Regex, regex::Error> {
            Regex::new(pattern)
        }
    }

    pub async fn eval_v1_expr(
        env: &TestEnv,
        version: V1,
        source: &str,
    ) -> Result<Value, Diagnostic> {
        eval_v1_expr_with_context(
            TestEvaluationContext::new(env, SupportedVersion::V1(version)).await,
            source,
        )
        .await
    }

    pub async fn eval_v1_expr_with_stdio(
        env: &TestEnv,
        version: V1,
        source: &str,
        stdout: impl Into<Value>,
        stderr: impl Into<Value>,
    ) -> Result<Value, Diagnostic> {
        eval_v1_expr_with_context(
            TestEvaluationContext::new(env, SupportedVersion::V1(version))
                .await
                .with_stdout(stdout)
                .with_stderr(stderr),
            source,
        )
        .await
    }

    pub async fn eval_v1_expr_with_context(
        context: TestEvaluationContext<'_>,
        source: &str,
    ) -> Result<Value, Diagnostic> {
        let source = source.trim();
        let mut parser = v1::Parser::new(Lexer::new(source));
        let marker = parser.start();
        match v1::expr(&mut parser, marker) {
            Ok(()) => {
                // This call to `next` is important as `next` adds any remaining
                // buffered events
                assert!(
                    parser.next().is_none(),
                    "parser is not finished; expected a single expression with no remaining tokens"
                );
                let output = parser.finish();
                assert_eq!(
                    output.diagnostics.first(),
                    None,
                    "the provided WDL source failed to parse"
                );
                let expr = Expr::cast(SyntaxNode::new_root(construct_tree(source, output.events)))
                    .expect("should be an expression");

                let mut evaluator = ExprEvaluator::new(context);
                evaluator.evaluate_expr(&expr).await
            }
            Err((marker, diagnostic)) => {
                marker.abandon(&mut parser);
                Err(diagnostic.into())
            }
        }
    }

    #[tokio::test]
    async fn literal_none_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Two, "None").await.unwrap();
        assert_eq!(value.to_string(), "None");
    }

    #[tokio::test]
    async fn literal_bool_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Two, "true").await.unwrap();
        assert_eq!(value.unwrap_boolean(), true);

        let value = eval_v1_expr(&env, V1::Two, "false").await.unwrap();
        assert_eq!(value.unwrap_boolean(), false);
    }

    #[tokio::test]
    async fn literal_int_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Two, "12345").await.unwrap();
        assert_eq!(value.unwrap_integer(), 12345);

        let value = eval_v1_expr(&env, V1::Two, "-54321").await.unwrap();
        assert_eq!(value.unwrap_integer(), -54321);

        let value = eval_v1_expr(&env, V1::Two, "0xdeadbeef").await.unwrap();
        assert_eq!(value.unwrap_integer(), 0xDEADBEEF);

        // Legacy octal literals are only valid in WDL 1.0
        let value = eval_v1_expr(&env, V1::Zero, "0777").await.unwrap();
        assert_eq!(value.unwrap_integer(), 0o777);

        let value = eval_v1_expr(&env, V1::Two, "0o777").await.unwrap();
        assert_eq!(value.unwrap_integer(), 0o777);

        let value = eval_v1_expr(&env, V1::Two, "0O17").await.unwrap();
        assert_eq!(value.unwrap_integer(), 0o17);

        let value = eval_v1_expr(&env, V1::Two, "0b101010").await.unwrap();
        assert_eq!(value.unwrap_integer(), 42);

        let value = eval_v1_expr(&env, V1::Two, "-0B1").await.unwrap();
        assert_eq!(value.unwrap_integer(), -1);

        let value = eval_v1_expr(&env, V1::Two, "-0o1000000000000000000000")
            .await
            .unwrap();
        assert_eq!(value.unwrap_integer(), i64::MIN);

        let value = eval_v1_expr(&env, V1::Two, "-9223372036854775808")
            .await
            .unwrap();
        assert_eq!(value.unwrap_integer(), -9223372036854775808);

        let diagnostic = eval_v1_expr(&env, V1::Two, "9223372036854775808")
            .await
            .expect_err("should fail");
        assert_eq!(
            diagnostic.message(),
            "literal integer exceeds the range for a 64-bit signed integer \
             (-9223372036854775808..=9223372036854775807)"
        );

        let diagnostic = eval_v1_expr(&env, V1::Two, "-9223372036854775809")
            .await
            .expect_err("should fail");
        assert_eq!(
            diagnostic.message(),
            "literal integer exceeds the range for a 64-bit signed integer \
             (-9223372036854775808..=9223372036854775807)"
        );
    }

    #[tokio::test]
    async fn literal_float_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Two, "12345.6789").await.unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 12345.6789);

        let value = eval_v1_expr(&env, V1::Two, "-12345.6789").await.unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), -12345.6789);

        let value = eval_v1_expr(&env, V1::Two, "1.7976931348623157E+308")
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 1.797_693_134_862_315_7E308);

        let value = eval_v1_expr(&env, V1::Two, "-1.7976931348623157E+308")
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), -1.797_693_134_862_315_7E308);

        let diagnostic = eval_v1_expr(&env, V1::Two, "2.7976931348623157E+308")
            .await
            .expect_err("should fail");
        assert_eq!(
            diagnostic.message(),
            "literal float exceeds the range for a 64-bit float \
             (-1.7976931348623157e308..=+1.7976931348623157e308)"
        );

        let diagnostic = eval_v1_expr(&env, V1::Two, "-2.7976931348623157E+308")
            .await
            .expect_err("should fail");
        assert_eq!(
            diagnostic.message(),
            "literal float exceeds the range for a 64-bit float \
             (-1.7976931348623157e308..=+1.7976931348623157e308)"
        );
    }

    #[tokio::test]
    async fn literal_string_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Two, "'hello\nworld'").await.unwrap();
        assert_eq!(value.unwrap_string().as_str(), "hello\nworld");

        let value = eval_v1_expr(&env, V1::Two, r#""hello world""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "hello world");

        let value = eval_v1_expr(
            &env,
            V1::Two,
            r#"<<<
        <<< hello \\ \${foo} \~{bar}  \
            world \>\>\>
    >>>"#,
        )
        .await
        .unwrap();
        assert_eq!(
            value.unwrap_string().as_str(),
            "<<< hello \\ ${foo} ~{bar}  world >>>"
        );

        let value = eval_v1_expr(
            &env,
            V1::Two,
            r#""\\\n\r\t\'\"\~\$\101\x41\u0041\U00000041\?""#,
        )
        .await
        .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "\\\n\r\t'\"~$AAAA\\?");
    }

    #[tokio::test]
    async fn string_placeholders() {
        let mut env = TestEnv::default();
        env.insert_name("str", PrimitiveValue::new_string("foo"));
        env.insert_name("file", PrimitiveValue::new_file("bar"));
        env.insert_name("dir", PrimitiveValue::new_directory("baz"));
        env.insert_name("salutation", PrimitiveValue::new_string("hello"));
        env.insert_name("name1", Value::new_none(Type::None));
        env.insert_name("name2", PrimitiveValue::new_string("Fred"));
        env.insert_name("spaces", PrimitiveValue::new_string("  "));
        env.insert_name("name", PrimitiveValue::new_string("Henry"));
        env.insert_name("company", PrimitiveValue::new_string("Acme"));

        let value = eval_v1_expr(&env, V1::Two, r#""~{None}""#).await.unwrap();
        assert_eq!(value.unwrap_string().as_str(), "");

        let value = eval_v1_expr(&env, V1::Two, r#""~{default="hi" None}""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "hi");

        let value = eval_v1_expr(&env, V1::Two, r#""~{true}""#).await.unwrap();
        assert_eq!(value.unwrap_string().as_str(), "true");

        let value = eval_v1_expr(&env, V1::Two, r#""~{false}""#).await.unwrap();
        assert_eq!(value.unwrap_string().as_str(), "false");

        let value = eval_v1_expr(&env, V1::Two, r#""~{true="yes" false="no" false}""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "no");

        let value = eval_v1_expr(&env, V1::Two, r#""~{12345}""#).await.unwrap();
        assert_eq!(value.unwrap_string().as_str(), "12345");

        let value = eval_v1_expr(&env, V1::Two, r#""~{12345.6789}""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "12345.678900");

        let value = eval_v1_expr(&env, V1::Two, r#""~{str}""#).await.unwrap();
        assert_eq!(value.unwrap_string().as_str(), "foo");

        let value = eval_v1_expr(&env, V1::Two, r#""~{file}""#).await.unwrap();
        assert_eq!(value.unwrap_string().as_str(), "bar");

        let value = eval_v1_expr(&env, V1::Two, r#""~{dir}""#).await.unwrap();
        assert_eq!(value.unwrap_string().as_str(), "baz");

        let value = eval_v1_expr(&env, V1::Two, r#""~{sep="+" [1,2,3]} = ~{1 + 2 + 3}""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "1+2+3 = 6");

        env.insert_name(
            "empty",
            Array::new(ArrayType::new(PrimitiveType::String), Vec::<Value>::new()).unwrap(),
        );
        let value = eval_v1_expr(&env, V1::Two, r#""~{sep="+" empty}""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "");

        let value = eval_v1_expr(&env, V1::Two, r#""~{sep="+" prefix("-i ", empty)}""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "");

        let diagnostic = eval_v1_expr(&env, V1::Two, r#""~{[1, 2, 3]}""#)
            .await
            .expect_err("should fail");
        assert_eq!(
            diagnostic.message(),
            "cannot coerce type `Array[Int]` to type `String`"
        );

        let value = eval_v1_expr(
            &env,
            V1::Two,
            r#""~{salutation + ' ' + name1 + ', '}nice to meet you!""#,
        )
        .await
        .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "nice to meet you!");

        let value = eval_v1_expr(
            &env,
            V1::Two,
            r#""${salutation + ' ' + name2 + ', '}nice to meet you!""#,
        )
        .await
        .unwrap();
        assert_eq!(
            value.unwrap_string().as_str(),
            "hello Fred, nice to meet you!"
        );

        let value = eval_v1_expr(
            &env,
            V1::Two,
            r#"
    <<<
        ~{spaces}Hello ~{name},
        ~{spaces}Welcome to ~{company}!
    >>>"#,
        )
        .await
        .unwrap();
        assert_eq!(
            value.unwrap_string().as_str(),
            "  Hello Henry,\n  Welcome to Acme!"
        );

        let value = eval_v1_expr(
            &env,
            V1::Two,
            r#""~{1 + 2 + 3 + 4 * 10 * 10} ~{"~{<<<~{'!' + '='}>>>}"} ~{10**3}""#,
        )
        .await
        .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "406 != 1000");
    }

    #[tokio::test]
    async fn placeholder_unrelated_error() {
        let mut env = TestEnv::default();
        env.insert_name("opt", Value::new_none(Type::None));
        env.insert_name("sopt", Value::new_none(Type::None));
        env.insert_name("aopt", Value::new_none(Type::None));
        env.insert_name(
            "a",
            Array::new(
                ArrayType::new(PrimitiveType::Integer),
                vec![Value::from(1), Value::from(2), Value::from(3)],
            )
            .unwrap(),
        );

        for version in [V1::Zero, V1::One, V1::Two, V1::Three, V1::Four] {
            for (source, expected) in [
                (r#""~{a[10]}""#, "array index 10 is out of range"),
                (
                    r#""~{select_first([opt, 5]) + a[10]}""#,
                    "array index 10 is out of range",
                ),
                (
                    r#""~{select_first([opt]) + a[10]}""#,
                    "array index 10 is out of range",
                ),
                (
                    r#""~{select_first([opt, 5]) / 0}""#,
                    "attempt to divide by zero",
                ),
                (r#""~{opt / 0}""#, "attempt to divide by zero"),
                (r#""~{opt / 0.0}""#, "attempt to divide by zero"),
                (r#""~{opt / -0.0}""#, "attempt to divide by zero"),
                (r#""~{opt % 0}""#, "attempt to divide by zero"),
                (r#""~{opt % 0.0}""#, "attempt to divide by zero"),
                (
                    r#""~{length([opt, 5]) + a[10]}""#,
                    "array index 10 is out of range",
                ),
                (
                    r#""~{select_all([opt, 5])[10]}""#,
                    "array index 10 is out of range",
                ),
                (
                    r#""~{length([opt, 5, a[10]])}""#,
                    "array index 10 is out of range",
                ),
                (
                    r#""~{if opt == None then a[10] else 0}""#,
                    "array index 10 is out of range",
                ),
                (r#""~{[opt, 1][5]}""#, "array index 5 is out of range"),
                (
                    r#""~{a[opt]}""#,
                    "type mismatch: expected index to be type `Int`, but found built-in type \
                     `None`",
                ),
                (
                    r#""~{length(select_first([opt]))}""#,
                    "type mismatch: argument to function `length` expects type `Object`, type \
                     `String`, generic type `Array[X]`, or generic type `Map[K, V]`, but found \
                     built-in type `None`",
                ),
                (
                    r#""~{select_first([])}""#,
                    "call to function `select_first` failed: array is empty",
                ),
                (
                    r#""~{sopt + ("a" + select_first([]))}""#,
                    "call to function `select_first` failed: array is empty",
                ),
                (
                    r#""~{select_first([opt, 5]) + select_first([])}""#,
                    "call to function `select_first` failed: array is empty",
                ),
                (r#""~{opt} ~{a[10]}""#, "array index 10 is out of range"),
                (
                    r#""~{select_first([opt])} ~{a[10]}""#,
                    "array index 10 is out of range",
                ),
                (r#""~{aopt[a[10]]}""#, "array index 10 is out of range"),
                (r#""~{aopt[1 / 0]}""#, "attempt to divide by zero"),
                (r#""~{"~{opt}x" + 1 / 0}""#, "attempt to divide by zero"),
                (
                    r#""~{"~{a[10]}" + select_first([opt])}""#,
                    "array index 10 is out of range",
                ),
                (
                    r#""~{(if defined(select_first([opt])) then "a" else "b") + "~{a[10]}"}""#,
                    "array index 10 is out of range",
                ),
            ] {
                let diagnostic = match eval_v1_expr(&env, version, source).await {
                    Ok(_) => panic!("{source} should fail on WDL {version}"),
                    Err(diagnostic) => diagnostic,
                };
                assert_eq!(diagnostic.message(), expected, "{source} on WDL {version}");
            }
        }

        let diagnostic = eval_v1_expr(&env, V1::Four, r#""~{opt! + a[10]}""#)
            .await
            .expect_err("should fail with array index out of range");
        assert_eq!(diagnostic.message(), "array index 10 is out of range");
    }

    #[tokio::test]
    async fn placeholder_none_would_cause_error() {
        let mut env = TestEnv::default();
        env.insert_name("opt", Value::new_none(Type::None));
        env.insert_name("sopt", Value::new_none(Type::None));
        env.insert_name("bopt", Value::new_none(Type::None));
        env.insert_name("aopt", Value::new_none(Type::None));
        env.insert_name("popt", Value::new_none(Type::None));

        for version in [V1::Zero, V1::One, V1::Two, V1::Three, V1::Four] {
            for source in [
                r#""~{select_first([opt])}""#,
                r#""~{defined(select_first([opt]))}""#,
                r#""~{select_first([select_first([opt]), 5])}""#,
                r#""~{select_first([opt]) == None}""#,
                r#""~{if true then select_first([opt]) else 0}""#,
                r#""~{sopt + select_first([opt, 5])}""#,
                r#""~{"~{select_first([opt])}"}""#,
                r#""~{default="d" select_first([opt])}""#,
                r#""~{(if defined(select_first([opt])) then "a" else "b") + "~{5}"}""#,
                r#""~{opt + 5}""#,
                r#""~{opt - 5}""#,
                r#""~{opt * 5}""#,
                r#""~{opt / 5}""#,
                r#""~{opt % 5}""#,
                r#""~{5 + opt}""#,
                r#""~{5 - opt}""#,
                r#""~{5 * opt}""#,
                r#""~{5 / opt}""#,
                r#""~{5 % opt}""#,
                r#""~{opt < 5}""#,
                r#""~{opt >= 5}""#,
                r#""~{5 <= opt}""#,
                r#""~{-opt}""#,
                r#""~{!bopt}""#,
                r#""~{bopt || true}""#,
                r#""~{bopt && false}""#,
                r#""~{false || bopt}""#,
                r#""~{true && bopt}""#,
                r#""~{aopt[0]}""#,
                r#""~{popt.left}""#,
            ] {
                let value = eval_v1_expr(&env, version, source)
                    .await
                    .unwrap_or_else(|_| panic!("{source} should evaluate on WDL {version}"));
                assert_eq!(
                    value.unwrap_string().as_str(),
                    "",
                    "{source} on WDL {version}"
                );
            }

            for (source, expected) in [
                (r#""~{opt}""#, ""),
                (r#""x~{opt}y""#, "xy"),
                (r#""~{defined(opt)}""#, "false"),
                (r#""~{opt == None}""#, "true"),
                (r#""~{opt != 5}""#, "true"),
                (r#""~{true || bopt}""#, "true"),
                (r#""~{false && bopt}""#, "false"),
                (r#""~{defined("x" + sopt)}""#, "false"),
                (r#""~{select_first(["x" + sopt, "d"])}""#, "d"),
                (r#""~{select_first([opt, 5])}""#, "5"),
                (r#""~{sep="," select_all([opt, 5])}""#, "5"),
                (r#""~{select_first([opt])} ~{5}""#, " 5"),
                (r#""~{defined("~{select_first([opt])}")}""#, "true"),
                (r#""~{"~{select_first([opt])}" + "bar"}""#, "bar"),
                (r#""a~{"~{select_first([opt])}b"}c""#, "abc"),
            ] {
                let value = eval_v1_expr(&env, version, source)
                    .await
                    .unwrap_or_else(|_| panic!("{source} should evaluate on WDL {version}"));
                assert_eq!(
                    value.unwrap_string().as_str(),
                    expected,
                    "{source} on WDL {version}"
                );
            }
        }

        for version in [V1::Two, V1::Three, V1::Four] {
            for source in [r#""~{opt ** 5}""#, r#""~{5 ** opt}""#] {
                let value = eval_v1_expr(&env, version, source)
                    .await
                    .unwrap_or_else(|_| panic!("{source} should evaluate on WDL {version}"));
                assert_eq!(
                    value.unwrap_string().as_str(),
                    "",
                    "{source} on WDL {version}"
                );
            }
        }

        for source in [
            r#""~{opt!}""#,
            r#""~{defined(opt!)}""#,
            r#""~{opt! == None}""#,
            r#""~{select_first([opt!], 5)}""#,
        ] {
            let value = eval_v1_expr(&env, V1::Four, source)
                .await
                .unwrap_or_else(|_| panic!("{source} should evaluate"));
            assert_eq!(value.unwrap_string().as_str(), "", "{source}");
        }

        let value = eval_v1_expr(&env, V1::Four, r#""x~{opt!}y""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "xy");

        let value = eval_v1_expr(&env, V1::Four, r#""~{"~{"foo" + sopt!}" + "bar"}""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "bar");
    }

    #[tokio::test]
    async fn literal_array_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Two, "[]").await.unwrap();
        assert_eq!(value.unwrap_array().to_string(), "[]");

        let value = eval_v1_expr(&env, V1::Two, "[1, 2, 3]").await.unwrap();
        assert_eq!(value.unwrap_array().to_string(), "[1, 2, 3]");

        let value = eval_v1_expr(&env, V1::Two, "[[1], [2], [3.0]]")
            .await
            .unwrap();
        assert_eq!(
            value.unwrap_array().to_string(),
            "[[1.000000], [2.000000], [3.000000]]"
        );

        let value = eval_v1_expr(&env, V1::Two, r#"["foo", "bar", "baz"]"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_array().to_string(), r#"["foo", "bar", "baz"]"#);
    }

    #[tokio::test]
    async fn literal_pair_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Two, "(true, false)").await.unwrap();
        assert_eq!(value.unwrap_pair().to_string(), "(true, false)");

        let value = eval_v1_expr(&env, V1::Two, "([1, 2, 3], [4, 5, 6])")
            .await
            .unwrap();
        assert_eq!(value.unwrap_pair().to_string(), "([1, 2, 3], [4, 5, 6])");

        let value = eval_v1_expr(&env, V1::Two, "([], {})").await.unwrap();
        assert_eq!(value.unwrap_pair().to_string(), "([], {})");

        let value = eval_v1_expr(&env, V1::Two, r#"("foo", "bar")"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_pair().to_string(), r#"("foo", "bar")"#);
    }

    #[tokio::test]
    async fn literal_map_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Two, "{}").await.unwrap();
        assert_eq!(value.unwrap_map().to_string(), "{}");

        let value = eval_v1_expr(&env, V1::Two, "{ 1: 2, 3: 4, 5: 6 }")
            .await
            .unwrap();
        assert_eq!(value.unwrap_map().to_string(), "{1: 2, 3: 4, 5: 6}");

        let value = eval_v1_expr(&env, V1::Two, r#"{"foo": "bar", "baz": "qux"}"#)
            .await
            .unwrap();
        assert_eq!(
            value.unwrap_map().to_string(),
            r#"{"foo": "bar", "baz": "qux"}"#
        );

        let value = eval_v1_expr(&env, V1::Two, r#"{"foo": { 1: 2 }, "baz": {}}"#)
            .await
            .unwrap();
        assert_eq!(
            value.unwrap_map().to_string(),
            r#"{"foo": {1: 2}, "baz": {}}"#
        );

        let value = eval_v1_expr(&env, V1::Two, r#"{"foo": 100, "baz": 2.5}"#)
            .await
            .unwrap();
        assert_eq!(
            value.unwrap_map().to_string(),
            r#"{"foo": 100.000000, "baz": 2.500000}"#
        );
    }

    #[tokio::test]
    async fn literal_object_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Two, "object {}").await.unwrap();
        assert_eq!(value.unwrap_object().to_string(), "object {}");

        let value = eval_v1_expr(&env, V1::Two, "object { foo: 2, bar: 4, baz: 6 }")
            .await
            .unwrap();
        assert_eq!(
            value.unwrap_object().to_string(),
            "object {foo: 2, bar: 4, baz: 6}"
        );

        let value = eval_v1_expr(&env, V1::Two, r#"object {foo: "bar", baz: "qux"}"#)
            .await
            .unwrap();
        assert_eq!(
            value.unwrap_object().to_string(),
            r#"object {foo: "bar", baz: "qux"}"#
        );

        let value = eval_v1_expr(
            &env,
            V1::Two,
            r#"object {foo: { 1: 2 }, bar: [], qux: "jam"}"#,
        )
        .await
        .unwrap();
        assert_eq!(
            value.unwrap_object().to_string(),
            r#"object {foo: {1: 2}, bar: [], qux: "jam"}"#
        );

        let value = eval_v1_expr(
            &env,
            V1::Two,
            r#"object {foo: 1.0, bar: object { baz: "qux" }}"#,
        )
        .await
        .unwrap();
        assert_eq!(
            value.unwrap_object().to_string(),
            r#"object {foo: 1.000000, bar: object {baz: "qux"}}"#
        );
    }

    #[tokio::test]
    async fn literal_struct_expr() {
        let mut env = TestEnv::default();
        let bar_ty: Type = StructType::new(
            "Bar",
            [
                ("foo", PrimitiveType::File),
                ("bar", PrimitiveType::Integer),
            ],
        )
        .into();

        let foo_ty = StructType::new(
            "Foo",
            [
                ("foo", PrimitiveType::Float.into()),
                ("bar", bar_ty.clone()),
            ],
        );

        env.insert_struct("Foo", foo_ty);
        env.insert_struct("Bar", bar_ty);

        let mut base_dir = env.base_dir().to_string();
        base_dir.push(std::path::MAIN_SEPARATOR);

        let value = eval_v1_expr(
            &env,
            V1::Two,
            r#"Foo { foo: 1.0, bar: Bar { foo: "baz", bar: 2 }}"#,
        )
        .await
        .unwrap();
        assert_eq!(
            value.unwrap_struct().to_string().replace(&base_dir, ""),
            r#"Foo {foo: 1.000000, bar: Bar {foo: "baz", bar: 2}}"#
        );

        let value = eval_v1_expr(&env, V1::Two,r#"Foo { foo: 1, bar: Bar { foo: "baz", bar: 2 }} == Foo { foo: 1.0, bar: Bar { foo: "baz", bar: 2 }}"#)
            .await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Two,r#"Foo { foo: 1, bar: Bar { foo: "baz", bar: 2 }} == Foo { foo: 1.0, bar: Bar { foo: "jam", bar: 2 }}"#)
            .await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Two,r#"Foo { foo: 1, bar: Bar { foo: "baz", bar: 2 }} != Foo { foo: 1.0, bar: Bar { foo: "baz", bar: 2 }}"#)
            .await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Two,r#"Foo { foo: 1, bar: Bar { foo: "baz", bar: 2 }} != Foo { foo: 1.0, bar: Bar { foo: "jam", bar: 2 }}"#)
            .await.unwrap();
        assert!(value.unwrap_boolean());
    }

    #[tokio::test]
    async fn name_ref_expr() {
        let mut env = TestEnv::default();
        env.insert_name("foo", 1234);
        let value = eval_v1_expr(&env, V1::Zero, r#"foo"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), 1234);

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"bar"#).await.unwrap_err();
        assert_eq!(diagnostic.message(), "unknown name `bar`");
    }

    #[tokio::test]
    async fn parenthesized_expr() {
        let mut env = TestEnv::default();
        env.insert_name("foo", 1234);
        let value = eval_v1_expr(&env, V1::Zero, r#"(foo - foo) + (1234 - foo)"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_integer(), 0);
    }

    #[tokio::test]
    async fn if_expr() {
        let mut env = TestEnv::default();
        env.insert_name("foo", true);
        env.insert_name("bar", false);
        env.insert_name("baz", PrimitiveValue::new_file("file"));

        let mut base_dir = env.base_dir().to_string();
        base_dir.push(std::path::MAIN_SEPARATOR);

        let value = eval_v1_expr(&env, V1::Zero, r#"if (foo) then "foo" else "bar""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "foo");

        let value = eval_v1_expr(&env, V1::Zero, r#"if (bar) then "foo" else "bar""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "bar");

        let value = eval_v1_expr(&env, V1::Zero, r#"if (foo) then 1234 else 0.5"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 1234.0);

        let value = eval_v1_expr(&env, V1::Zero, r#"if (bar) then 1234 else 0.5"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 0.5);

        let value = eval_v1_expr(&env, V1::Zero, r#"if (foo) then baz else "str""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_file().as_str(), "file");

        let value = eval_v1_expr(&env, V1::Zero, r#"if (bar) then baz else "path""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_file().as_str().replace(&base_dir, ""), "path");
    }

    #[tokio::test]
    async fn logical_not_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Zero, r#"!true"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"!false"#).await.unwrap();
        assert!(value.unwrap_boolean());
    }

    #[tokio::test]
    async fn unwrap_expr() {
        let mut env = TestEnv::default();
        env.insert_name("maybe_five", 5);
        env.insert_name("none", Value::new_none(Type::None));
        env.insert_name("salutation", PrimitiveValue::new_string("hello"));
        env.insert_name("name1", Value::new_none(Type::None));
        env.insert_name("name2", PrimitiveValue::new_string("Fred"));

        let value = eval_v1_expr(&env, V1::Four, "maybe_five!").await.unwrap();
        assert_eq!(value.unwrap_integer(), 5);

        let value = eval_v1_expr(&env, V1::Four, "maybe_five! + 10")
            .await
            .unwrap();
        assert_eq!(value.unwrap_integer(), 15);

        let value = eval_v1_expr(&env, V1::Four, "-maybe_five!").await.unwrap();
        assert_eq!(value.unwrap_integer(), -5);

        let value = eval_v1_expr(&env, V1::Four, "[1, None][0]!").await.unwrap();
        assert_eq!(value.unwrap_integer(), 1);

        let value = eval_v1_expr(&env, V1::Four, "maybe_five! == 5")
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let diagnostic = eval_v1_expr(&env, V1::Four, "none!").await.unwrap_err();
        assert_eq!(diagnostic.message(), "cannot unwrap a `None` value");

        let diagnostic = eval_v1_expr(&env, V1::Four, "[1, None][1]!")
            .await
            .unwrap_err();
        assert_eq!(diagnostic.message(), "cannot unwrap a `None` value");

        let value = eval_v1_expr(
            &env,
            V1::Four,
            r#""~{salutation + ' ' + name1! + ' '}nice to meet you!""#,
        )
        .await
        .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "nice to meet you!");

        let value = eval_v1_expr(
            &env,
            V1::Four,
            r#""~{salutation + ' ' + name2! + ', '}nice to meet you!""#,
        )
        .await
        .unwrap();
        assert_eq!(
            value.unwrap_string().as_str(),
            "hello Fred, nice to meet you!"
        );

        let diagnostic = eval_v1_expr(&env, V1::Three, "maybe_five!")
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "use of the unwrap operator requires WDL version 1.4"
        );
    }

    #[tokio::test]
    async fn negation_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Zero, r#"-1234"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), -1234);

        let value = eval_v1_expr(&env, V1::Zero, r#"-(1234)"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), -1234);

        let value = eval_v1_expr(&env, V1::Zero, r#"----1234"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), 1234);

        let value = eval_v1_expr(&env, V1::Zero, r#"-1234.5678"#).await.unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), -1234.5678);

        let value = eval_v1_expr(&env, V1::Zero, r#"-(1234.5678)"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), -1234.5678);

        let value = eval_v1_expr(&env, V1::Zero, r#"----1234.5678"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 1234.5678);
    }

    #[tokio::test]
    async fn logical_or_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Zero, r#"false || false"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"false || true"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true || false"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true || true"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true || nope"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"false || nope"#)
            .await
            .unwrap_err();
        assert_eq!(diagnostic.message(), "unknown name `nope`");
    }

    #[tokio::test]
    async fn logical_and_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Zero, r#"false && false"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"false && true"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true && false"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true && true"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"false && nope"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"true && nope"#)
            .await
            .unwrap_err();
        assert_eq!(diagnostic.message(), "unknown name `nope`");
    }

    #[tokio::test]
    async fn equality_expr() {
        let mut env = TestEnv::default();
        env.insert_name("foo", PrimitiveValue::new_file("foo"));
        env.insert_name("bar", PrimitiveValue::new_directory("bar"));

        let value = eval_v1_expr(&env, V1::Zero, r#"None == None"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true == true"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234 == 1234"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234 == 4321"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234 == 1234.0"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"4321 == 1234.0"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234.0 == 1234"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234.0 == 4321"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234.5678 == 1234.5678"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234.5678 == 8765.4321"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" == "foo""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" == "bar""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" == foo"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" == bar"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"foo == "foo""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"foo == "bar""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"bar == "bar""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"bar == "foo""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"(1234, "bar") == (1234, "bar")"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"(1234, "bar") == (1234, "baz")"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"[1, 2, 3] == [1, 2, 3]"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"[1] == [2, 3]"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"[1] == [2]"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"{"foo": 1, "bar": 2, "baz": 3} == {"foo": 1, "bar": 2, "baz": 3}"#,
        )
        .await
        .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"{"foo": 1, "bar": 2, "baz": 3} == {"foo": 1, "baz": 3, "bar": 2}"#,
        )
        .await
        .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"{"foo": 1, "bar": 2, "baz": 3} == {"foo": 1, "baz": 3}"#,
        )
        .await
        .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"{"foo": 1, "bar": 2, "baz": 3} == {"foo": 3, "bar": 2, "baz": 1}"#,
        )
        .await
        .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"object {foo: 1, bar: 2, baz: "3"} == object {foo: 1, bar: 2, baz: "3"}"#,
        )
        .await
        .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"object {foo: 1, bar: 2, baz: "3"} == object {foo: 1, baz: "3"}"#,
        )
        .await
        .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"object {foo: 1, bar: 2, baz: "3"} == object {foo: 3, bar: 2, baz: "1"}"#,
        )
        .await
        .unwrap();
        assert!(!value.unwrap_boolean());

        // Note: struct equality is handled in the struct literal test
    }

    #[tokio::test]
    async fn inequality_expr() {
        let mut env = TestEnv::default();
        env.insert_name("foo", PrimitiveValue::new_file("foo"));
        env.insert_name("bar", PrimitiveValue::new_directory("bar"));

        let value = eval_v1_expr(&env, V1::Zero, r#"None != None"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true != true"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234 != 1234"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234 != 4321"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234 != 1234.0"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"4321 != 1234.0"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234.0 != 1234"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234.0 != 4321"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234.5678 != 1234.5678"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1234.5678 != 8765.4321"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" != "foo""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" != "bar""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" != foo"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" != bar"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"foo != "foo""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"foo != "bar""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"bar != "bar""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"bar != "foo""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"(1234, "bar") != (1234, "bar")"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"(1234, "bar") != (1234, "baz")"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"[1, 2, 3] != [1, 2, 3]"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"[1] != [2, 3]"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"[1] != [2]"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"{"foo": 1, "bar": 2, "baz": 3} != {"foo": 1, "bar": 2, "baz": 3}"#,
        )
        .await
        .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"{"foo": 1, "bar": 2, "baz": 3} != {"foo": 1, "baz": 3}"#,
        )
        .await
        .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"{"foo": 1, "bar": 2, "baz": 3} != {"foo": 3, "bar": 2, "baz": 1}"#,
        )
        .await
        .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"object {foo: 1, bar: 2, baz: "3"} != object {foo: 1, bar: 2, baz: "3"}"#,
        )
        .await
        .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"object {foo: 1, bar: 2, baz: "3"} != object {foo: 1, baz: "3"}"#,
        )
        .await
        .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(
            &env,
            V1::Zero,
            r#"object {foo: 1, bar: 2, baz: "3"} != object {foo: 3, bar: 2, baz: "1"}"#,
        )
        .await
        .unwrap();
        assert!(value.unwrap_boolean());

        // Note: struct inequality is handled in the struct literal test
    }

    #[tokio::test]
    async fn less_expr() {
        let mut env = TestEnv::default();
        env.insert_name("foo", PrimitiveValue::new_file("foo"));
        env.insert_name("bar", PrimitiveValue::new_directory("bar"));

        let value = eval_v1_expr(&env, V1::Zero, r#"false < true"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true < false"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true < true"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0 < 1"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 < 0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 < 1"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0 < 1.0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 < 0.0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 < 1.0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0.0 < 1"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 < 0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 < 1"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0.0 < 1.0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 < 0.0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 < 1.0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""bar" < "foo""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" < "bar""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" < "foo""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"bar < "foo""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"bar < bar"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"foo < "bar""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"foo < foo"#).await.unwrap();
        assert!(!value.unwrap_boolean());
    }

    #[tokio::test]
    async fn less_equal_expr() {
        let mut env = TestEnv::default();
        env.insert_name("foo", PrimitiveValue::new_file("foo"));
        env.insert_name("bar", PrimitiveValue::new_directory("bar"));

        let value = eval_v1_expr(&env, V1::Zero, r#"false <= true"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true <= false"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true <= true"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0 <= 1"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 <= 0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 <= 1"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0 <= 1.0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 <= 0.0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 <= 1.0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0.0 <= 1"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 <= 0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 <= 1"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0.0 <= 1.0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 <= 0.0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 <= 1.0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""bar" <= "foo""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" <= "bar""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" <= "foo""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"bar <= "foo""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"bar <= bar"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"foo <= "bar""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"foo <= foo"#).await.unwrap();
        assert!(value.unwrap_boolean());
    }

    #[tokio::test]
    async fn greater_expr() {
        let mut env = TestEnv::default();
        env.insert_name("foo", PrimitiveValue::new_file("foo"));
        env.insert_name("bar", PrimitiveValue::new_directory("bar"));

        let value = eval_v1_expr(&env, V1::Zero, r#"false > true"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true > false"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true > true"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0 > 1"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 > 0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 > 1"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0 > 1.0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 > 0.0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 > 1.0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0.0 > 1"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 > 0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 > 1"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0.0 > 1.0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 > 0.0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 > 1.0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""bar" > "foo""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" > "bar""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" > "foo""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"bar > "foo""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"bar > bar"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"foo > "bar""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"foo > foo"#).await.unwrap();
        assert!(!value.unwrap_boolean());
    }

    #[tokio::test]
    async fn greater_equal_expr() {
        let mut env = TestEnv::default();
        env.insert_name("foo", PrimitiveValue::new_file("foo"));
        env.insert_name("bar", PrimitiveValue::new_directory("bar"));

        let value = eval_v1_expr(&env, V1::Zero, r#"false >= true"#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true >= false"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"true >= true"#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0 >= 1"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 >= 0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 >= 1"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0 >= 1.0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 >= 0.0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1 >= 1.0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0.0 >= 1"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 >= 0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 >= 1"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"0.0 >= 1.0"#).await.unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 >= 0.0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"1.0 >= 1.0"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""bar" >= "foo""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" >= "bar""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" >= "foo""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"bar >= "foo""#)
            .await
            .unwrap();
        assert!(!value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"bar >= bar"#).await.unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"foo >= "bar""#)
            .await
            .unwrap();
        assert!(value.unwrap_boolean());

        let value = eval_v1_expr(&env, V1::Zero, r#"foo >= foo"#).await.unwrap();
        assert!(value.unwrap_boolean());
    }

    #[tokio::test]
    async fn addition_expr() {
        let mut env = TestEnv::default();
        env.insert_name("foo", PrimitiveValue::new_file("foo"));
        env.insert_name("bar", PrimitiveValue::new_directory("bar"));

        let value = eval_v1_expr(&env, V1::Zero, r#"1 + 2 + 3 + 4"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_integer(), 10);

        let value = eval_v1_expr(&env, V1::Zero, r#"10 + 20.0 + 30 + 40.0"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 100.0);

        let value = eval_v1_expr(&env, V1::Zero, r#"100.0 + 200 + 300.0 + 400"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 1000.0);

        let value = eval_v1_expr(&env, V1::Zero, r#"1000.5 + 2000.5 + 3000.5 + 4000.5"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 10002.0);

        let diagnostic = eval_v1_expr(&env, V1::Zero, &format!(r#"{max} + 1"#, max = i64::MAX))
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "evaluation of arithmetic expression resulted in overflow"
        );

        let diagnostic = eval_v1_expr(
            &env,
            V1::Zero,
            &format!(r#"{max:?} + {max:?}"#, max = f64::MAX),
        )
        .await
        .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "evaluation of arithmetic expression resulted in overflow"
        );

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" + 1234"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "foo1234");

        let value = eval_v1_expr(&env, V1::Zero, r#"1234 + "foo""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "1234foo");

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" + 1234.456"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "foo1234.456000");

        let value = eval_v1_expr(&env, V1::Zero, r#"1234.456 + "foo""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "1234.456000foo");

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" + "bar""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "foobar");

        let value = eval_v1_expr(&env, V1::Zero, r#""bar" + "foo""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "barfoo");

        let value = eval_v1_expr(&env, V1::Zero, r#"foo + "bar""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "foobar");

        let value = eval_v1_expr(&env, V1::Zero, r#""bar" + foo"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "barfoo");

        let value = eval_v1_expr(&env, V1::Zero, r#""foo" + bar"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "foobar");

        let value = eval_v1_expr(&env, V1::Zero, r#"bar + "foo""#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "barfoo");
    }

    #[tokio::test]
    async fn subtraction_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Zero, r#"-1 - 2 - 3 - 4"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_integer(), -10);

        let value = eval_v1_expr(&env, V1::Zero, r#"-10 - 20.0 - 30 - 40.0"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), -100.0);

        let value = eval_v1_expr(&env, V1::Zero, r#"-100.0 - 200 - 300.0 - 400"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), -1000.0);

        let value = eval_v1_expr(&env, V1::Zero, r#"-1000.5 - 2000.5 - 3000.5 - 4000.5"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), -10002.0);

        let diagnostic = eval_v1_expr(&env, V1::Zero, &format!(r#"{min} - 1"#, min = i64::MIN))
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "evaluation of arithmetic expression resulted in overflow"
        );

        let diagnostic = eval_v1_expr(
            &env,
            V1::Zero,
            &format!(r#"{min:?} - {max:?}"#, min = f64::MIN, max = f64::MAX),
        )
        .await
        .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "evaluation of arithmetic expression resulted in overflow"
        );
    }

    #[tokio::test]
    async fn multiplication_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Zero, r#"1 * 2 * 3 * 4"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_integer(), 24);

        let value = eval_v1_expr(&env, V1::Zero, r#"10 * 20.0 * 30 * 40.0"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 240000.0);

        let value = eval_v1_expr(&env, V1::Zero, r#"100.0 * 200 * 300.0 * 400"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 2400000000.0);

        let value = eval_v1_expr(&env, V1::Zero, r#"1000.5 * 2000.5 * 3000.5 * 4000.5"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 24025008751250.063);

        let diagnostic = eval_v1_expr(&env, V1::Zero, &format!(r#"{max} * 2"#, max = i64::MAX))
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "evaluation of arithmetic expression resulted in overflow"
        );

        let diagnostic = eval_v1_expr(&env, V1::Zero, &format!(r#"{max:?} * 2"#, max = f64::MAX))
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "evaluation of arithmetic expression resulted in overflow"
        );
    }

    #[tokio::test]
    async fn division_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Zero, r#"5 / 2"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), 2);

        let value = eval_v1_expr(&env, V1::Zero, r#"10 / 20.0 / 30 / 40.0"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 0.00041666666666666664);

        let value = eval_v1_expr(&env, V1::Zero, r#"100.0 / 200 / 300.0 / 400"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 4.166666666666667e-6);

        let value = eval_v1_expr(&env, V1::Zero, r#"1000.5 / 2000.5 / 3000.5 / 4000.5"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 4.166492759125078e-8);

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"10 / 0"#).await.unwrap_err();
        assert_eq!(diagnostic.message(), "attempt to divide by zero");

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"10.0 / 0.0"#)
            .await
            .unwrap_err();
        assert_eq!(diagnostic.message(), "attempt to divide by zero");

        let diagnostic = eval_v1_expr(&env, V1::Zero, &format!(r#"{min} / -1"#, min = i64::MIN))
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "evaluation of arithmetic expression resulted in overflow"
        );

        let diagnostic = eval_v1_expr(
            &env,
            V1::Zero,
            &format!(r#"{max:?} / ( 1 / {max:?})"#, max = f64::MAX),
        )
        .await
        .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "evaluation of arithmetic expression resulted in overflow"
        );
    }

    #[tokio::test]
    async fn modulo_expr() {
        let env = TestEnv::default();
        let value = eval_v1_expr(&env, V1::Zero, r#"5 % 2"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), 1);

        let value = eval_v1_expr(&env, V1::Zero, r#"5.5 % 2"#).await.unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 1.5);

        let value = eval_v1_expr(&env, V1::Zero, r#"5 % 2.5"#).await.unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 0.0);

        let value = eval_v1_expr(&env, V1::Zero, r#"5.25 % 1.3"#).await.unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 0.04999999999999982);

        // The quotient is truncated toward zero, so the result takes the sign
        // of the left-hand operand
        let value = eval_v1_expr(&env, V1::Zero, r#"-5 % 2"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), -1);

        let value = eval_v1_expr(&env, V1::Zero, r#"5 % -2"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), 1);

        let value = eval_v1_expr(&env, V1::Zero, r#"-5 % -2"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), -1);

        let value = eval_v1_expr(&env, V1::Zero, r#"5.5 % 2.0"#).await.unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 1.5);

        let value = eval_v1_expr(&env, V1::Zero, r#"-5.5 % 2.0"#).await.unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), -1.5);

        let value = eval_v1_expr(&env, V1::Zero, r#"5.5 % -2.0"#).await.unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 1.5);

        // The exact result is zero even though the intermediate quotient
        // overflows
        let value = eval_v1_expr(&env, V1::Zero, &format!(r#"{min} % -1"#, min = i64::MIN))
            .await
            .unwrap();
        assert_eq!(value.unwrap_integer(), 0);

        for expr in ["5 % 0", "5.5 % 0", "5 % 0.0", "5.5 % 0.0", "5.5 % -0.0"] {
            let diagnostic = eval_v1_expr(&env, V1::Zero, expr).await.unwrap_err();
            assert_eq!(diagnostic.message(), "attempt to divide by zero", "{expr}");
        }
    }

    #[tokio::test]
    async fn exponentiation_expr() {
        let env = TestEnv::default();
        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"10 ** 0"#)
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "use of the exponentiation operator requires WDL version 1.2"
        );

        let value = eval_v1_expr(&env, V1::Two, r#"5 ** 2 ** 2"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), 625);

        let value = eval_v1_expr(&env, V1::Two, r#"5 ** 2.0 ** 2"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 625.0);

        let value = eval_v1_expr(&env, V1::Two, r#"5 ** 2 ** 2.0"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 625.0);

        let value = eval_v1_expr(&env, V1::Two, r#"5.0 ** 2.0 ** 2.0"#)
            .await
            .unwrap();
        approx::assert_relative_eq!(value.unwrap_float(), 625.0);

        let diagnostic = eval_v1_expr(&env, V1::Two, &format!(r#"{max} ** 2"#, max = i64::MAX))
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "evaluation of arithmetic expression resulted in overflow"
        );

        let diagnostic = eval_v1_expr(&env, V1::Two, &format!(r#"{max:?} ** 2"#, max = f64::MAX))
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "evaluation of arithmetic expression resulted in overflow"
        );
    }

    #[tokio::test]
    async fn call_expr() {
        // This test will just check for errors; testing of the function
        // implementations is in `stdlib.rs`
        let env = TestEnv::default();
        let diagnostic = eval_v1_expr(&env, V1::Zero, "min(1, 2)").await.unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "this use of function `min` requires a minimum WDL version of 1.1"
        );

        let diagnostic = eval_v1_expr(&env, V1::Zero, "min(1, 2, 3, 4, 5, 6, 7, 8, 9, 10)")
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "this use of function `min` requires a minimum WDL version of 1.1"
        );

        let diagnostic = eval_v1_expr(&env, V1::One, "min(1)").await.unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "function `min` requires at least 2 arguments but 1 was supplied"
        );

        let diagnostic = eval_v1_expr(&env, V1::One, "min(1, 2, 3)")
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "function `min` requires no more than 2 arguments but 3 were supplied"
        );

        let diagnostic = eval_v1_expr(&env, V1::One, "min(1, 2, 3, 4, 5, 6, 7, 8, 9, 10)")
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "function `min` requires no more than 2 arguments but 10 were supplied"
        );

        let diagnostic = eval_v1_expr(&env, V1::One, "min(true, 2)")
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "type mismatch: argument to function `min` expects type `Int` or type `Float`, but \
             found type `Boolean`"
        );
    }

    #[tokio::test]
    async fn index_expr() {
        let mut env = TestEnv::default();
        let array_ty = ArrayType::new(PrimitiveType::Integer);
        let map_ty = MapType::new(PrimitiveType::String, PrimitiveType::Integer);

        env.insert_name("foo", Array::new(array_ty, [1, 2, 3, 4, 5]).unwrap());
        env.insert_name(
            "bar",
            Map::new(
                map_ty,
                [
                    (PrimitiveValue::new_string("foo"), 1),
                    (PrimitiveValue::new_string("bar"), 2),
                ],
            )
            .unwrap(),
        );
        env.insert_name("baz", PrimitiveValue::new_file("bar"));

        let value = eval_v1_expr(&env, V1::Zero, r#"foo[1]"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), 2);

        let value = eval_v1_expr(&env, V1::Zero, r#"foo[foo[[1, 2, 3][0]]]"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_integer(), 3);

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"foo[10]"#)
            .await
            .unwrap_err();
        assert_eq!(diagnostic.message(), "array index 10 is out of range");

        let value = eval_v1_expr(&env, V1::Zero, r#"foo["1"]"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), 2);

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"foo["10"]"#)
            .await
            .unwrap_err();
        assert_eq!(diagnostic.message(), "array index 10 is out of range");

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"foo[true]"#)
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "type mismatch: expected index to be type `Int`, but found type `Boolean`"
        );

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"foo["abc"]"#)
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "type mismatch: expected type `Int`, but found type `String`: cannot coerce type \
             `String` to type `Int`: `abc` is not a valid integer"
        );

        let value = eval_v1_expr(&env, V1::Zero, r#"bar["foo"]"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), 1);

        let value = eval_v1_expr(&env, V1::Zero, r#"bar[baz]"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), 2);

        let value = eval_v1_expr(&env, V1::Zero, r#"foo[bar["foo"]]"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_integer(), 2);

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"bar["does not exist"]"#)
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "the map does not contain an entry for the specified key"
        );

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"bar[1]"#).await.unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "type mismatch: expected index to be type `String`, but found type `Int`"
        );

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"1[0]"#).await.unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "indexing is only allowed on `Array` and `Map` types"
        );
    }

    #[tokio::test]
    async fn access_expr() {
        let mut env = TestEnv::default();
        let pair_ty = PairType::new(PrimitiveType::Integer, PrimitiveType::String);
        let struct_ty = StructType::new(
            "Foo",
            [
                ("foo", PrimitiveType::Integer),
                ("bar", PrimitiveType::String),
            ],
        );

        env.insert_name(
            "foo",
            Pair::new(pair_ty, 1, PrimitiveValue::new_string("foo")).unwrap(),
        );
        env.insert_name(
            "bar",
            Struct::new(
                struct_ty,
                [
                    ("foo", 1.into()),
                    ("bar", PrimitiveValue::new_string("bar")),
                ],
            )
            .unwrap(),
        );
        env.insert_name("baz", 1);

        let value = eval_v1_expr(&env, V1::Zero, r#"foo.left"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), 1);

        let value = eval_v1_expr(&env, V1::Zero, r#"foo.right"#).await.unwrap();
        assert_eq!(value.unwrap_string().as_str(), "foo");

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"foo.bar"#)
            .await
            .unwrap_err();
        assert_eq!(diagnostic.message(), "cannot access a pair with name `bar`");

        let value = eval_v1_expr(&env, V1::Zero, r#"bar.foo"#).await.unwrap();
        assert_eq!(value.unwrap_integer(), 1);

        let value = eval_v1_expr(&env, V1::Zero, r#"bar.bar"#).await.unwrap();
        assert_eq!(value.unwrap_string().as_str(), "bar");

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"bar.baz"#)
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "struct `Foo` does not have a member named `baz`"
        );

        let value = eval_v1_expr(&env, V1::Zero, r#"object { foo: 1, bar: "bar" }.foo"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_integer(), 1);

        let value = eval_v1_expr(&env, V1::Zero, r#"object { foo: 1, bar: "bar" }.bar"#)
            .await
            .unwrap();
        assert_eq!(value.unwrap_string().as_str(), "bar");

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"object { foo: 1, bar: "bar" }.baz"#)
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "object does not have a member named `baz`"
        );

        let diagnostic = eval_v1_expr(&env, V1::Zero, r#"baz.foo"#)
            .await
            .unwrap_err();
        assert_eq!(diagnostic.message(), "cannot access type `Int`");
    }

    #[tokio::test]
    async fn empty_map_access() {
        // This test will to ensure accessing an empty map does not panic
        let env = TestEnv::default();
        let diagnostic = eval_v1_expr(&env, V1::Zero, "{}['foo']").await.unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "the map does not contain an entry for the specified key"
        );
    }

    #[tokio::test]
    async fn string_operator_coercions() {
        let env = TestEnv::default();

        approx::assert_relative_eq!(
            eval_v1_expr(&env, V1::Two, r#"-"1.5""#)
                .await
                .unwrap()
                .unwrap_float(),
            -1.5
        );
        assert!(eval_v1_expr(&env, V1::Two, r#"-"bad""#).await.is_err());

        approx::assert_relative_eq!(
            eval_v1_expr(&env, V1::Two, r#""5" - 2"#)
                .await
                .unwrap()
                .unwrap_float(),
            3.0
        );
        approx::assert_relative_eq!(
            eval_v1_expr(&env, V1::Two, r#""2" * "3""#)
                .await
                .unwrap()
                .unwrap_float(),
            6.0
        );
        assert!(eval_v1_expr(&env, V1::Two, r#""5" - "bad""#).await.is_err());
        assert_eq!(
            eval_v1_expr(&env, V1::Two, r#""1" + 2"#)
                .await
                .unwrap()
                .unwrap_string()
                .as_str(),
            "12"
        );
        assert_eq!(
            eval_v1_expr(&env, V1::Two, r#""1" + "2""#)
                .await
                .unwrap()
                .unwrap_string()
                .as_str(),
            "12"
        );

        assert!(
            eval_v1_expr(&env, V1::Two, r#"1 == "1""#)
                .await
                .unwrap()
                .unwrap_boolean()
        );
        assert!(
            eval_v1_expr(&env, V1::Two, r#""1" < 2"#)
                .await
                .unwrap()
                .unwrap_boolean()
        );
        assert!(
            eval_v1_expr(&env, V1::Two, r#"true == "TRUE""#)
                .await
                .unwrap()
                .unwrap_boolean()
        );
        assert!(
            !eval_v1_expr(&env, V1::Two, r#""a" == "b""#)
                .await
                .unwrap()
                .unwrap_boolean()
        );
        assert!(eval_v1_expr(&env, V1::Two, r#"1 == "bad""#).await.is_err());

        assert_eq!(
            eval_v1_expr(&env, V1::Two, r#"{ 1: "one" }["1"]"#)
                .await
                .unwrap()
                .unwrap_string()
                .as_str(),
            "one"
        );
        assert!(
            eval_v1_expr(&env, V1::Two, r#"{ 1: "one" }["bad"]"#)
                .await
                .is_err()
        );

        let diagnostic = eval_v1_expr(&env, V1::Two, r#"!"bad""#).await.unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "type mismatch: expected type `Boolean`, but found type `String`: cannot coerce type \
             `String` to type `Boolean`: `bad` is not a valid boolean"
        );
        let diagnostic = eval_v1_expr(&env, V1::Two, r#"if "bad" then 1 else 2"#)
            .await
            .unwrap_err();
        assert_eq!(
            diagnostic.message(),
            "type mismatch: expected type `Boolean`, but found type `String`: cannot coerce type \
             `String` to type `Boolean`: `bad` is not a valid boolean"
        );
        assert!(
            eval_v1_expr(&env, V1::Two, r#""true" && !"false""#)
                .await
                .unwrap()
                .unwrap_boolean()
        );
    }
}
