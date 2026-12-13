//! Prelude module for convenient imports.
//!
//! Re-exports the most commonly used types so that
//! `use quantsupport::prelude::*;` brings everything into scope.

pub use crate::{
    ad::{
        scalar::Scalar, CompiledFunction, CompiledKernel, CompiledProgram, DerivativeOrder, Graph,
        ImplicitDerivatives, PathSums, Recorded, Recording, RecordingScope,
    },
    core::{
        cashflowaggregation::{
            CashflowAggregator, CouponDetails, GrossCashflowAggregator, NetCashflowAggregator,
        },
        collateral::{
            DiscountPolicy, Discountable, FixedIncomeDiscountPolicy, SingleCurveCSADiscountPolicy,
        },
        elements::{
            curveelement::{
                ADCurveElement, CreditCurveElement, DiscountCurveElement, DividendCurveElement,
            },
            montecarlosimulationelement::{
                ADMonteCarloSimulationElement, MonteCarloSimulationElement,
            },
            volatilitycubelement::{ADVolatilityCubeElement, VolatilityCubeElement},
            volatilitysurfaceelement::{ADVolatilitySurfaceElement, VolatilitySurfaceElement},
        },
        evaluationresults::{
            CashflowKind, CashflowRow, CashflowsTable, EvaluationResults, SensitivityMap,
        },
        evaluator::Evaluator,
        forwardmarket::{
            advanceintime::AdvanceInTime,
            configuration::{
                CurveRoll, FixingRoll, ForwardMarketConfiguration, MarketAdvancementDetails,
                VolatilityRoll,
            },
            source::ForwardMarketSource,
        },
        instrument::{AssetClass, Instrument},
        makeinstrument::MakeInstrument,
        makeportfolioaccumulator::MakePortfolioAccumulator,
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            constructedelementstore::{ConstructedElementStore, SharedElement},
            discountrequest::DiscountRequest,
            fixingrequest::FixingRequest,
            forwardraterequest::ForwardRateRequest,
            fxrequest::FxRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            marketview::MarketView,
            pathdependentrequest::PathDependentRequest,
            spotrequest::SpotRequest,
        },
        marketsnapshot::MarketSnapshot,
        marketsnapshotstore::MarketSnapshotStore,
        pillars::Pillars,
        portfolio::{
            summarize_cashflows, Portfolio, PortfolioAccumulator, PortfolioCashflowForecast,
        },
        pricer::Pricer,
        pricerconfiguration::{
            FourierGridConfiguration, InstrumentType, PricerConfiguration, PricerImplementation,
            PricingModelConfiguration, TimeGridConfiguration,
        },
        pricerstate::PricerState,
        pricingcontext::PricingContext,
        request::{
            HandleAccruedAmount, HandleCashflows, HandleFairRate, HandleModifiedDuration,
            HandleSensitivities, HandleValue, HandleYieldToMaturity, LegsProvider, Request,
        },
        riskcontext::{RiskContext, ZeroRateRisk},
        snapshotselector::{SnapshotSelectionRule, SnapshotSelector},
        trade::{Side, Trade},
        visitable::{Visitable, Visitor},
    },
    currencies::{currency::Currency, currencydetails::CurrencyDetails},
    indices::{
        fxpair::FxPair,
        marketindex::{MarketIndex, MarketIndexDetails},
        quotetype::QuoteType,
        rateindex::{RateIndexDetails, SwapConventions},
    },
    instruments::{
        cashflows::{
            cashflow::{Cashflow, SimpleCashflow},
            cashflowtype::CashflowType,
            coupons::{LinearCoupon, NonLinearCoupon},
            fixedratecoupon::FixedRateCoupon,
            floatingratecoupon::FloatingRateCoupon,
            leg::Leg,
            makeleg::{MakeLeg, PaymentStructure, RateType},
        },
        credit::creditdefaultswap::{CdsTrade, CreditDefaultSwap},
        credit::makecreditdefaultswap::MakeCreditDefaultSwap,
        equity::{
            equityeuropeanoption::{
                EquityEuropeanOption, EquityEuropeanOptionTrade, EuroOptionType,
            },
            equityforward::{EquityForward, EquityForwardTrade},
            futures::{Futures, FuturesTrade},
            makeequityeuropeanoption::MakeEquityEuropeanOption,
            makeequityforward::MakeEquityForward,
            makefutures::MakeFutures,
        },
        fixedincome::{
            bondpricinganchor::BondPricingAnchor,
            bondterms::BondTerms,
            callschedule::CallScheduleEntry,
            fixedratebond::{FixedRateBond, FixedRateBondTrade},
            fixedratedeposit::{FixedRateDeposit, FixedRateDepositTrade},
            floatingratenote::{FloatingRateNote, FloatingRateNoteTrade},
            loan::{Loan, LoanTrade},
            loanrepaymentstructure::LoanRepaymentStructure,
            makefixedratebond::MakeFixedRateBond,
            makefixedratedeposit::MakeFixedRateDeposit,
            makefloatingratenote::MakeFloatingRateNote,
            makeloan::MakeLoan,
            makesteppedcouponbond::MakeSteppedCouponBond,
            steppedcouponbond::{SteppedCouponBond, SteppedCouponBondTrade},
        },
        fx::{
            fxeuropeanoption::{FxEuropeanOption, FxEuropeanOptionTrade},
            fxforward::{FxForward, FxForwardSettlement, FxForwardTrade},
            makefxeuropeanoption::MakeFxEuropeanOption,
            makefxforward::MakeFxForward,
        },
        rates::{
            basisswap::{BasisSwap, BasisSwapTrade},
            capfloor::{CapFloor, CapFloorTrade, CapFloorType},
            capletfloorlet::{CapletFloorlet, CapletFloorletTrade, CapletFloorletType},
            europeanswaption::{EuropeanSwaption, EuropeanSwaptionTrade, SwaptionType},
            fixfloatcrosscurrencyswap::{
                FixFloatCrossCurrencySwap, FixFloatCrossCurrencySwapTrade,
            },
            floatfloatcrosscurrencyswap::{
                FloatFloatCrossCurrencySwap, FloatFloatCrossCurrencySwapTrade,
            },
            makebasisswap::MakeBasisSwap,
            makecapfloor::MakeCapFloor,
            makecapletfloorlet::MakeCapletFloorlet,
            makeeuropeanswaption::MakeSwaption,
            makefixfloatcrosscurrencyswap::MakeFixFloatCrossCurrencySwap,
            makefloatfloatcrosscurrencyswap::MakeFloatFloatCrossCurrencySwap,
            makeovernightindexswap::MakeOvernightIndexSwap,
            makeratefutures::MakeRateFutures,
            makeswap::MakeSwap,
            oisconventions::{
                OisConventions, OisPillar, OvernightAveraging, OvernightCouponConventions,
            },
            overnightindexswap::{OvernightIndexSwap, OvernightIndexSwapTrade},
            ratefutures::{RateFutures, RateFuturesTrade},
            swap::{Swap, SwapTrade},
        },
    },
    math::{
        interpolation::{
            extrapolation::ExtrapolationPolicy,
            interpolator::{Interpolate, Interpolator, StaticInterpolate},
        },
        probability::normcdf::NormCDF,
        solvers::{bisection::Bisection, newtonraphson::NewtonRaphson},
    },
    models::{
        hullwhite::{
            hullwhitecalibration::HullWhiteTimeDependentVolatility,
            hullwhitecalibrationquality::{
                HullWhiteCalibrationQuality, HullWhiteCalibrationRecord,
            },
            hullwhitemodel::HullWhite,
        },
        lgm::simulation::LgmSimulationConfig,
        lgm::{
            lgmcomponents::{LgmEquityModel, LgmFxModel, LgmRateModel},
            lgmmarketmodel::LgmMarketModel,
        },
        modelconfiguration::{
            GaussianRateModelParameters, GaussianRateParameterSource, LognormalModelParameters,
            LognormalParameterSource, ModelConfiguration, ParameterSource, SimulationConfiguration,
        },
        montecarloengine::{PathGenerator, TimeDependentVolatility},
        prepaymentmodel::PrepaymentModel,
        prepaymentmodelconfiguration::PrepaymentModelConfiguration,
        prepaymentmodelstate::PrepaymentModelState,
    },
    pricers::{
        cashflows::discountedcashflowpricer::DiscountedCashflowPricer,
        credit::cdspricer::CdsPricer,
        equity::{
            blackeuropeanoptionpricer::BlackEuropeanOptionPricer,
            blackmceuropeanoptionpricer::BlackMCEuropeanOptionPricer,
        },
        fixedincome::{
            backwardfourierevolutionbondpricer::BackwardFourierEvolutionBondPricer,
            bondpricer::BondPricer, loanpricer::LoanPricer,
            treebasedbondpricer::TreeBasedBondPricer,
        },
        fx::{fxeuropeanoptionpricer::FxEuropeanOptionPricer, fxforwardpricer::FxForwardPricer},
        portfoliopricer::PortfolioPricer,
        rates::{
            closedformblackcapletpricer::ClosedFormBlackCapletPricer,
            closedformblackcappricer::ClosedFormBlackCapPricer,
            closedformblackswaptionpricer::ClosedFormBlackSwaptionPricer,
            closedformhullwhiteswaptionpricer::ClosedFormHullWhiteSwaptionPricer,
            ratefuturespricer::RateFuturesPricer,
        },
        scriptedproductpricer::ScriptedProductPricer,
        xvapricer::XvaPricer,
    },
    quotes::{
        fixingstore::FixingStore,
        fxstore::{FxRateRecord, FxStore},
        quote::{
            BondCalibrationStrategy, FxForwardCalibrationStrategy, Level, Quote, QuoteDetails,
            QuoteInstrument, QuoteLevels, SabrParameter,
        },
        quoteselector::QuoteSelector,
        quotestore::{QuoteRecord, QuoteStore, QuoteStoreRecords},
        scenario::{Scenario, ScenarioType, Shock},
    },
    rates::{
        bootstrapping::{
            bootstrapdiscountpolicy::BootstrapDiscountPolicy,
            creditcurvebootstrapper::CreditCurveBootstrapper,
            creditcurveconfiguration::CreditCurveConfiguration,
            curveconfiguration::CurveConfiguration, multicurvebootstrapper::MultiCurveBootstrapper,
        },
        compounding::Compounding,
        interestrate::{InterestRate, RateDefinition},
        yieldtermstructure::{
            discounttermstructure::DiscountTermStructure,
            flatforwardtermstructure::FlatForwardTermStructure,
            interestratestermstructure::InterestRatesTermStructure,
            tenorbasedzeroratetermstructure::TenorBasedZeroRateTermStructure,
            zeroratetermstructure::ZeroRateTermStructure,
        },
    },
    scripting::{
        makescriptedproduct::MakeScriptedProduct,
        nodes::event::{CodedEvent, Event, EventStream},
        product::{ScriptedProduct, ScriptedTrade},
        request::SimulationDataRequest,
        runtime::{
            ExpectedCashflow, ParallelScriptEvaluation, ScriptEngine, ScriptModelCallback,
            ScriptModelSetup,
        },
        visitors::evaluator::Value as ScriptValue,
    },
    simulations::{
        generatedsimulation::GeneratedMonteCarloSimulation, simulation::MonteCarloSimulation,
        simulationbuilder::SimulationBuilder,
    },
    time::{
        calendar::Calendar,
        calendars::traits::{ImplCalendar, IsCalendar},
        date::{Date, NaiveDateExt},
        datetime::DateTime,
        daycounter::DayCounter,
        enums::{
            BusinessDayConvention, DateGenerationRule, Frequency, IMMMonth, Month, TimeUnit,
            Weekday,
        },
        imm::IMM,
        period::Period,
        schedule::{MakeSchedule, Schedule},
    },
    utils::errors::{QSError, Result},
    utils::plot::Plot,
    volatility::{
        interpolatedvolatilitycube::InterpolatedVolatilityCube,
        interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
        modelcalibration::{CalibrationBasket, CalibrationSource, ModelCalibrationConfiguration},
        orientedfxvolsurface::OrientedFxVolSurface,
        sabr::{SabrParameters, SabrShape},
        sabrnode::SabrNode,
        sabrvolatilitycube::SabrVolatilityCube,
        sabrvolatilitysurface::SabrVolatilitySurface,
        smilemodel::{SabrSmileConfiguration, SmileModel},
        volatilitycube::VolatilityCube,
        volatilitycubebuilder::VolatilityCubeBuilder,
        volatilitycubeconfiguration::VolatilityCubeConfiguration,
        volatilityindexing::{SmileType, Strike, VolatilityType},
        volatilitysource::{
            bootstrap_black_term_volatility, ConstantVolatility, CubeTermVolatility,
            PiecewiseConstantVolatility, SurfaceTermVolatility, VolatilitySourceConfiguration,
        },
        volatilitysurface::VolatilitySurface,
        volatilitysurfacebuilder::VolatilitySurfaceBuilder,
        volatilitysurfaceconfiguration::VolatilitySurfaceConfiguration,
    },
    xva::{
        aggregator::{
            CreditCurveCvaFactory, CvaAggregator, CvaFactory, DvaAggregator, DvaFactory,
            FundingCurveFvaFactory, FvaAggregator, FvaFactory, XvaAggregator, XvaAggregatorFactory,
        },
        contigentclaim::ContingentClaim,
        csa::CsaTerms,
        engine::{FxModelConfig, LgmModelConfig, XvaEngine, XvaEngineConfig},
        makecontigentclaim::IntoContingentClaims,
        nettingportfolio::NettingPortfolio,
        nettingset::NettingSet,
        visitors::{
            claimcompressionpreprocessor::ClaimCompressionPreprocessor,
            claimpreprocessor::ClaimPreprocessor,
            exposureevaluator::{ExposureEvaluator, ExposureResult, NpvCube, XvaValue},
            fixingpreprocessor::FixingPreprocessor,
            marketmodel::MarketModel,
            preprocessorexecutor::PreprocessorExecutor,
        },
    },
};

// Settlement calendars and their combination rule.
pub use crate::time::calendars::{
    japan::Japan,
    jointcalendar::{JointCalendar, JointCalendarRule},
    unitedkingdom::UnitedKingdom,
};

pub use crate::pricers::equity::equityforwardpricer::EquityForwardPricer;

// Additional market calendars.
pub use crate::time::calendars::{
    australia::Australia, canada::Canada, china::China, denmark::Denmark, newzealand::NewZealand,
    norway::Norway, southafrica::SouthAfrica, southkorea::SouthKorea, sweden::Sweden,
    switzerland::Switzerland,
};
