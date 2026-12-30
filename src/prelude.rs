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
            fxrequest::FXRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            marketview::MarketView,
            pathdependentrequest::PathDependentRequest,
            rateobservationprovider::RateObservationProvider,
            spotrequest::SpotRequest,
        },
        marketsnapshot::MarketSnapshot,
        marketsnapshotstore::MarketSnapshotStore,
        pillars::Pillars,
        portfolio::{
            summarize_cashflows, AnyTrade, Portfolio, PortfolioAccumulator,
            PortfolioCashflowForecast,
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
        fxpair::FXPair,
        marketindex::{MarketIndex, MarketIndexDetails},
        quotetype::QuoteType,
        rateindex::{RateIndexDetails, SwapConventions},
    },
    instruments::{
        cashflows::{
            cashflow::{Cashflow, SimpleCashflow},
            cashflowtype::CashflowType,
            coupons::{resolve_coupon_rate, LinearCoupon, NonLinearCoupon},
            fixedratecoupon::FixedRateCoupon,
            floatingratecoupon::FloatingRateCoupon,
            leg::Leg,
            makeleg::{MakeLeg, PaymentStructure, RateType},
        },
        credit::creditdefaultswap::{CDSTrade, CreditDefaultSwap},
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
            fxeuropeanoption::{FXEuropeanOption, FXEuropeanOptionTrade},
            fxforward::{FXForward, FXForwardSettlement, FXForwardTrade},
            makefxeuropeanoption::MakeFXEuropeanOption,
            makefxforward::MakeFXForward,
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
                OISConventions, OISPillar, OvernightAveraging, OvernightCouponConventions,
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
        lgm::{
            lgmcomponents::{LGMEquityModel, LGMFXModel, LGMRateModel},
            lgmmarketmodel::LGMMarketModel,
            lgmmarketmodelbuilder::LGMMarketModelBuilder,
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
        credit::cdspricer::CDSPricer,
        equity::{
            blackeuropeanoptionpricer::BlackEuropeanOptionPricer,
            blackmceuropeanoptionpricer::BlackMCEuropeanOptionPricer,
        },
        fixedincome::{
            backwardfourierevolutionbondpricer::BackwardFourierEvolutionBondPricer,
            bondpricer::BondPricer, loanpricer::LoanPricer,
            treebasedbondpricer::TreeBasedBondPricer,
        },
        fx::{fxeuropeanoptionpricer::FXEuropeanOptionPricer, fxforwardpricer::FXForwardPricer},
        portfoliopricer::PortfolioPricer,
        rates::{
            closedformblackcapletpricer::ClosedFormBlackCapletPricer,
            closedformblackcappricer::ClosedFormBlackCapPricer,
            closedformhullwhiteswaptionpricer::ClosedFormHullWhiteSwaptionPricer,
            ratefuturespricer::RateFuturesPricer,
        },
    },
    quotes::{
        fixingstore::FixingStore,
        fxstore::{FXRateRecord, FXStore},
        quote::{
            BondCalibrationStrategy, FXForwardCalibrationStrategy, Level, Quote, QuoteDetails,
            QuoteInstrument, QuoteLevels,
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
            interestratestermstructure::InterestRatesTermStructure, primalcurve::PrimalCurve,
            tenorbasedzeroratetermstructure::TenorBasedZeroRateTermStructure,
            zeroratetermstructure::ZeroRateTermStructure,
        },
    },
    scripting::{
        makescriptedproduct::MakeScriptedProduct,
        nodes::event::{CodedEvent, Event, EventStream},
        product::ScriptedProduct,
        request::SimulationDataRequest,
        runtime::{
            ExpectedCashflow, ParallelScriptEvaluation, ScriptEngine, ScriptModelCallback,
            ScriptModelSetup,
        },
        visitors::evaluator::Value as ScriptValue,
    },
    simulations::{
        generatedsimulation::GeneratedMonteCarloSimulation, simulation::MonteCarloSimulation,
        simulationbuilder::SimulationBuilder, MarketModel, MarketRequirements, PathScenario,
        PreparedScenarios, SimulationRequest, SimulationResponse,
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
        orientedfxvolsurface::OrientedFXVolSurface,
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
            CVAAggregator, CVAFactory, CreditCurveCVAFactory, DVAAggregator, DVAFactory,
            FVAAggregator, FVAFactory, FundingCurveFVAFactory, XVAAggregator, XVAAggregatorFactory,
        },
        contigentclaim::{ContingentClaim, PartialFixing},
        csa::CSATerms,
        engine::{CDSSpreadSensitivity, FXModelConfig, LGMModelConfig, XVAEngine, XVAEngineConfig},
        makecontigentclaim::IntoContingentClaims,
        nettingset::NettingSet,
        visitors::{
            claimcompressionpreprocessor::ClaimCompressionPreprocessor,
            claimpreprocessor::ClaimPreprocessor,
            exposureevaluator::{ExposureEvaluator, ExposureResult, NPVCube, XVAValue},
            fixingpreprocessor::FixingPreprocessor,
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
    australia::Australia,
    canada::Canada,
    chile::{Chile, Market as ChileMarket},
    china::China,
    denmark::Denmark,
    newzealand::NewZealand,
    norway::Norway,
    southafrica::SouthAfrica,
    southkorea::SouthKorea,
    sweden::Sweden,
    switzerland::Switzerland,
};
